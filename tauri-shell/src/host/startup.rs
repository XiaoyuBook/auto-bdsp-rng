//! 将进程启动选项、可写数据目录和只读资产目录映射到业务网关。

use std::{
    env,
    ffi::{OsStr, OsString},
    fmt,
    fs::{self, File},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{self, Path, PathBuf},
};

use bdsp_core_gateway::{GatewayOptions, SyntheticOptions};
use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;

const SYNTHETIC_ENV: &str = "AUTO_BDSP_SYNTHETIC";
const SCENARIO_ENV: &str = "AUTO_BDSP_SYNTHETIC_SCENARIO";
const REPLAY_ENV: &str = "AUTO_BDSP_REPLAY_MANIFEST";
const DATA_ENV: &str = "AUTO_BDSP_DATA_DIR";

pub type StartupError = io::Error;

/// SPEC-09/9C：同一数据目录只能有一组写入者。宿主保留句柄，正常关闭或异常退出均由系统释放。
pub(crate) struct DataRootLock {
    _file: File,
}

#[derive(Debug)]
pub(crate) struct DataRootError {
    path: PathBuf,
    cause: io::Error,
}

impl fmt::Display for DataRootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.cause.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) {
            writeln!(f, "数据目录已被占用，请先关闭使用此目录的程序。")?;
        } else {
            writeln!(f, "无法使用数据目录，请检查路径与写入权限。{}", self.cause)?;
        }
        write!(
            f,
            "{}\n\n也可以用 --data-dir 指定另一个数据目录。",
            self.path.display()
        )
    }
}

impl std::error::Error for DataRootError {}

impl DataRootError {
    /// SPEC-9C：主窗尚未创建，改用原生对话框。只有玩家关闭提示后才让本次启动以非零状态退出。
    pub(crate) fn show(
        &self,
        dialog: impl FnOnce(String, Box<dyn FnOnce(bool) + Send>),
        exit: impl FnOnce(i32) + Send + 'static,
    ) {
        dialog(self.to_string(), Box::new(move |_| exit(1)));
    }
}

pub struct StartupOptions {
    synthetic: SyntheticOptions,
    data_dir: Option<PathBuf>,
}

impl StartupOptions {
    /// 读取当前进程的参数和环境变量，同一选项以命令行为准。
    /// 路径相对于启动时的工作目录。未知参数、非法参数值或路径解析失败时返回错误。
    pub fn from_process() -> Result<Self, StartupError> {
        Self::parse(env::args_os().skip(1), |name| env::var_os(name))
    }

    fn parse(
        args: impl IntoIterator<Item = OsString>,
        mut variable: impl FnMut(&str) -> Option<OsString>,
    ) -> Result<Self, StartupError> {
        let mut enabled = false;
        let mut scenario = None;
        let mut replay_manifest = None;
        let mut data_dir = None;
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--synthetic") => enabled = true,
                Some("--synthetic-scenario") => scenario = Some(next_value(&mut args, &arg)?),
                Some("--replay-manifest") => replay_manifest = Some(next_value(&mut args, &arg)?),
                Some("--data-dir") => data_dir = Some(next_value(&mut args, &arg)?),
                _ => {
                    return Err(invalid_input(format!(
                        "未知启动参数：{}",
                        arg.to_string_lossy()
                    )));
                }
            }
        }

        let mut get = |name| variable(name).filter(|value| !value.is_empty());
        let enabled = enabled || get(SYNTHETIC_ENV).is_some_and(|value| value == "1");
        let scenario = scenario
            .or_else(|| get(SCENARIO_ENV))
            .map(|name| {
                name.into_string()
                    .map_err(|_| invalid_input("合成场景名称必须为有效的 Unicode 文本。"))
            })
            .transpose()?;
        let replay_manifest = absolute_path(replay_manifest.or_else(|| get(REPLAY_ENV)))?;
        let data_dir = absolute_path(data_dir.or_else(|| get(DATA_ENV)))?;
        Ok(Self {
            synthetic: SyntheticOptions {
                enabled,
                scenario,
                replay_manifest,
            },
            data_dir,
        })
    }

    /// 返回可写数据根目录。未提供覆盖时使用 Tauri 的应用数据目录，此处不创建目录。
    pub fn data_root(&self, default_app_data_dir: &Path) -> PathBuf {
        self.data_dir
            .clone()
            .unwrap_or_else(|| default_app_data_dir.to_path_buf())
    }

    /// 按资源目录、EXE 旁、源码根目录的顺序查找只读资源，再独占实际的可写数据目录。
    /// 脚本缺失或无法独占时立即报错。调用方须将返回的句柄保留到正式宿主退出。
    pub fn gateway_options(
        &self,
        data_root: PathBuf,
        resource_dir: Option<&Path>,
    ) -> Result<(GatewayOptions, DataRootLock), Box<dyn std::error::Error>> {
        let exe = env::current_exe()?;
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent();
        let mut options = self.gateway_options_from_roots(
            data_root,
            resource_dir
                .into_iter()
                .chain(exe.parent())
                .chain(workspace),
        )?;
        options.resource_dir = resource_dir.map(Path::to_path_buf);
        // SPEC-09/9C：原子替换只能发布完整文件，两个进程仍会用旧快照覆盖另一方的策略或样本。
        // share_mode(0) 让 Windows 按文件身份拒绝第二个句柄及改名替换。只认占用状态，不删旧锁文件。
        let root = &options.config_dir;
        let file = fs::create_dir_all(root)
            .and_then(|()| {
                File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .share_mode(0)
                    .open(root.join(".bdsp-host.lock"))
            })
            .map_err(|cause| DataRootError {
                path: root.clone(),
                cause,
            })?;
        Ok((options, DataRootLock { _file: file }))
    }

    fn gateway_options_from_roots<'a>(
        &self,
        data_root: PathBuf,
        roots: impl Iterator<Item = &'a Path> + Clone,
    ) -> Result<GatewayOptions, StartupError> {
        let scripts_dir = roots
            .clone()
            .map(|root| root.join("script"))
            .find(|path| path.is_dir())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "找不到内置脚本目录 script/，请检查应用的随包资源。",
                )
            })?;
        let legacy_root = roots
            .flat_map(|root| {
                [
                    root.join("config"),
                    root.to_path_buf(),
                    root.join("third_party").join("Project_Xs_CHN"),
                ]
            })
            .find(|root| root.join("configs").is_dir());
        let mut options = GatewayOptions::new(data_root, scripts_dir);
        // 所有正式 WebView 经 /live 取图，帧事件只用于状态回放和叠加信息。
        options.live_preview = true;
        options.legacy_root = legacy_root;
        options.synthetic = self.synthetic.clone();
        Ok(options)
    }
}

fn next_value(args: &mut impl Iterator<Item = OsString>, flag: &OsStr) -> io::Result<OsString> {
    args.next()
        .filter(|value| !value.is_empty() && !value.as_encoded_bytes().starts_with(b"--"))
        .ok_or_else(|| invalid_input(format!("启动参数 {} 缺少值。", flag.to_string_lossy())))
}

fn absolute_path(value: Option<OsString>) -> io::Result<Option<PathBuf>> {
    value.map(path::absolute).transpose()
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_overrides_environment_per_option() -> io::Result<()> {
        let options = StartupOptions::parse(
            [
                "--synthetic-scenario",
                "blink64",
                "--data-dir",
                "玩家 数据",
                "--replay-manifest",
                "回放 1/manifest.json",
            ]
            .map(OsString::from),
            |key| match key {
                SYNTHETIC_ENV => Some(OsString::from("1")),
                SCENARIO_ENV => Some(OsString::from("ignored")),
                DATA_ENV => Some(OsString::from("ignored-data")),
                REPLAY_ENV => Some(OsString::from("ignored.json")),
                _ => None,
            },
        )?;
        assert!(options.synthetic.enabled);
        assert_eq!(options.synthetic.scenario.as_deref(), Some("blink64"));
        let replay = path::absolute("回放 1/manifest.json")?;
        assert_eq!(options.synthetic.replay_manifest.as_ref(), Some(&replay));
        assert_eq!(
            options.data_root(Path::new("default")),
            path::absolute("玩家 数据")?
        );
        Ok(())
    }

    #[test]
    fn defaults_and_incomplete_arguments() -> io::Result<()> {
        let options = StartupOptions::parse([], |_| None)?;
        assert!(!options.synthetic.enabled);
        assert_eq!(
            options.data_root(Path::new("default")),
            Path::new("default")
        );
        let options = StartupOptions::parse([OsString::from("--synthetic")], |_| None)?;
        assert!(options.synthetic.enabled);
        for args in [
            vec!["--misspelled"],
            vec!["--data-dir"],
            vec!["--replay-manifest", "--synthetic"],
        ] {
            let result = StartupOptions::parse(args.into_iter().map(OsString::from), |_| None);
            assert_eq!(
                result.err().map(|error| error.kind()),
                Some(io::ErrorKind::InvalidInput)
            );
        }
        Ok(())
    }

    #[test]
    fn same_data_root_rejects_competing_writers_until_the_host_closes() {
        // SPEC-09/9C：两个网关都读到普通 68、托管 69 后，后提交的普通 70 会把已提交的托管 71 回滚。
        // 共用目录的正式启动必须先拿到写入权。环境变量与命令行指向同一目录时也不能绕过。
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("玩家 数据");
        fs::create_dir(temp.path().join("script")).unwrap();
        let defaults = StartupOptions::parse([], |_| None).unwrap();
        let via_env =
            StartupOptions::parse([], |key| (key == DATA_ENV).then(|| data.clone().into()))
                .unwrap();
        let via_cli = StartupOptions::parse(
            [OsString::from("--data-dir"), data.join(".").into()],
            |_| None,
        )
        .unwrap();
        let open = |startup: &StartupOptions, fallback: &Path| {
            startup.gateway_options(startup.data_root(fallback), Some(temp.path()))
        };
        let first = open(&defaults, &data).unwrap();
        for (other, confirm) in [(&via_env, true), (&via_cli, false)] {
            let err = open(other, temp.path())
                .err()
                .expect("第二个写入者仍可覆盖旧快照")
                .downcast::<DataRootError>()
                .unwrap();
            // 只注入提示框关闭回调，不启动主窗、真实设备或通知。确定和关窗均不能提前退出。
            let (send, exit) = std::sync::mpsc::channel();
            err.show(
                |text, closed| {
                    assert!(text.contains("已被占用"));
                    assert!(text.contains("--data-dir"));
                    assert!(text.contains("玩家 数据"));
                    assert!(exit.try_recv().is_err());
                    closed(confirm);
                },
                move |code| send.send(code).unwrap(),
            );
            assert_eq!(exit.try_recv(), Ok(1));
        }
        let _other_data = open(&defaults, &temp.path().join("独立数据")).unwrap();
        drop(first);
        let _reopened = open(&via_env, temp.path()).unwrap();
    }

    #[test]
    fn data_root_lock_is_cross_process_and_released_without_running_destructors() {
        // SPEC-9C：子进程只准备网关参数，不连接设备。直接退出跳过 Rust 析构，模拟异常终止。
        const CHILD: &str = "BDSP_TEST_DATA_ROOT_CHILD";
        let options = StartupOptions::parse([], |_| None).unwrap();
        if let Some(root) = env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let result = options.gateway_options(root.join("data"), Some(&root));
            match result {
                Ok(_owner) => std::process::exit(23),
                Err(err) if err.is::<DataRootError>() && err.to_string().contains("已被占用") =>
                {
                    std::process::exit(24);
                }
                Err(err) => panic!("未预期的启动失败：{err}"),
            }
        }
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("script")).unwrap();
        let data = temp.path().join("data");
        let child = || {
            std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    concat!(
                        "host::startup::tests::",
                        "data_root_lock_is_cross_process_and_released_without_running_destructors"
                    ),
                ])
                .env(CHILD, temp.path())
                .status()
                .unwrap()
                .code()
        };
        let owner = options
            .gateway_options(data.clone(), Some(temp.path()))
            .unwrap();
        assert_eq!(child(), Some(24));
        drop(owner);
        assert_eq!(child(), Some(23));
        let _recovered = options.gateway_options(data, Some(temp.path())).unwrap();
    }

    #[test]
    fn invalid_data_root_is_not_reported_as_another_writer() {
        // SPEC-9C：路径错误同样无法安全读写，但不能误导玩家去关闭另一个程序或覆盖原文件。
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("script")).unwrap();
        let file = temp.path().join("existing");
        fs::write(&file, b"keep").unwrap();
        let err = StartupOptions::parse([], |_| None)
            .unwrap()
            .gateway_options(file.clone(), Some(temp.path()))
            .err()
            .unwrap();
        assert!(err.is::<DataRootError>());
        assert!(!err.to_string().contains("已被占用"));
        assert_eq!(fs::read(&file).unwrap(), b"keep");
    }

    #[test]
    fn packaged_assets_take_priority_and_config_falls_back_independently() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let bundle = temp.path().join("内置 资源");
        let adjacent = temp.path().join("EXE 位置");
        let workspace = temp.path().join("工作区");
        let data = temp.path().join("可写 数据");
        let vendor = workspace.join("third_party").join("Project_Xs_CHN");
        let options = StartupOptions::parse([], |_| None)?;
        let roots = || {
            [&bundle, &adjacent, &workspace]
                .into_iter()
                .map(PathBuf::as_path)
        };
        for root in roots() {
            fs::create_dir_all(root.join("script"))?;
        }
        fs::create_dir_all(vendor.join("configs"))?;
        let result = options.gateway_options_from_roots(data.clone(), roots())?;
        assert!(result.live_preview);
        assert_eq!(result.scripts_dir, bundle.join("script"));
        assert_eq!(result.legacy_root, Some(vendor));
        assert_eq!(result.config_dir, data);
        assert!(!data.exists());

        let bundle_config = bundle.join("config");
        fs::create_dir_all(bundle_config.join("configs"))?;
        fs::create_dir_all(adjacent.join("configs"))?;
        fs::remove_dir(bundle.join("script"))?;
        let result = options.gateway_options_from_roots(data, roots())?;
        assert_eq!(result.scripts_dir, adjacent.join("script"));
        assert_eq!(result.legacy_root, Some(bundle_config));
        Ok(())
    }

    #[test]
    fn bundled_project_xs_resources_only_include_json_configs() -> io::Result<()> {
        let conf_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
        let conf: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&conf_path)?).map_err(io::Error::other)?;
        let resources = conf["bundle"]["resources"]
            .as_object()
            .expect("bundle.resources 必须是对象映射");
        assert_eq!(
            resources
                .get("../third_party/Project_Xs_CHN/configs")
                .and_then(serde_json::Value::as_str),
            Some("config/configs")
        );
        // 仅携带预设 JSON，不再随包复制上游 PNG 模板和 LICENSE 文件。
        for (source, target) in resources {
            assert!(
                !source.contains("Project_Xs_CHN/images")
                    && !source.contains("Project_Xs_CHN/LICENSE")
                    && target.as_str() != Some("config/images")
                    && target.as_str() != Some("config/LICENSE"),
                "不应随包携带 Project_Xs 的 PNG 或 LICENSE：{source} -> {target}"
            );
        }
        Ok(())
    }
}
