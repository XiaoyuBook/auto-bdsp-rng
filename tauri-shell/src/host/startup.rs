//! 将进程启动选项、可写数据目录和只读资产目录映射到业务网关。

use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    path::{self, Path, PathBuf},
};

use bdsp_core_gateway::{GatewayOptions, SyntheticOptions};

const SYNTHETIC_ENV: &str = "AUTO_BDSP_SYNTHETIC";
const SCENARIO_ENV: &str = "AUTO_BDSP_SYNTHETIC_SCENARIO";
const REPLAY_ENV: &str = "AUTO_BDSP_REPLAY_MANIFEST";
const DATA_ENV: &str = "AUTO_BDSP_DATA_DIR";

pub type StartupError = io::Error;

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

    /// 使用已解析的可写数据目录组装网关参数。资源目录中的脚本和旧配置只读。
    /// 按资源目录、EXE 旁、源码根目录的顺序分别查找两类资源。脚本缺失时返回错误。
    pub fn gateway_options(
        &self,
        data_root: PathBuf,
        resource_dir: Option<&Path>,
    ) -> Result<GatewayOptions, StartupError> {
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
        Ok(options)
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
    use std::fs;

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
