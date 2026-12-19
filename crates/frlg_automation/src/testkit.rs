//! 合成的 2.0 脚本包，只供测试（FR-45）。
//!
//! 文本全部由本仓库编写，不含原版脚本：只放进生成器与本应用补丁需要的参数行和锚点，
//! 以及补丁与入口调用到的最小函数，使默认 CI（未设置 `FRLG_SCRIPT_PACKAGE`）也能走完
//! 参数写入、全部补丁、补丁后编译、标签检查、准备期取消与下界拒绝。脚本跑起来只打印、不发键，
//! 很快结束；对拍原版行为的用例仍需用户的真实脚本包。

use std::{fs, io, path::Path};

use crate::{package::EXPECTED_SCRIPT_FILE_COUNT, project::Entry, shiny_policy::LIB_FILES};

/// 生成的入口模板。两个入口相同，只有标题不同。
fn entry(title: &str) -> String {
    format!(
        r#"# 合成测试脚本包：{title}（本仓库编写，仅含生成器与补丁需要的结构）
$游戏版本文本 = "火红"
$Seed模式 = 0
$NX机型 = 1
$Seed校准方案 = 0
$Seed启动方案 = 0
$调试日志输出 = 1
$帧奇偶修正方案 = 1
$目标Seed = "0000"
$目标消耗帧 = 0
$目标宝可梦名称 = ""
$目标全国图鉴编号 = 0
$静态或野生 = "静态"
$宝可梦遭遇方法 = "草丛"
$宝可梦遭遇地点 = ""
$麻痹 = 0
$点到为止 = 0
$出闪后继续抓捕 = 0
$道具乱数模式 = 0
$队伍空位数量 = 1
# ============================进阶设置
$出闪录像 = 0
$非目标闪光停止 = 0
$HOME_BUFFER稳定低分自适应 = 0
$最小消耗帧 = $目标消耗帧 - 100
$Seed预校准索引_NS1 = 0
$Seed预校准索引_NS2 = 0
$Seed预校准索引 = 0
$识图阈值 = 90
$循环计数 = 0
$本轮物种命中 = 1
$Seed累计修正索引 = 0
$消耗帧实际执行修正量 = 0
$消耗帧本次新增修正量 = 0
$遭遇类型 = 1
$等级 = 0
$范围有效 = 0
$本轮流程结果 = 0
$反查准备成功 = 0
$反查细分成功 = 0
$校准成功 = 0
$能力页结果 = 0
IF $NX机型 == 1
    $Seed预校准索引 = $Seed预校准索引_NS1
ELSE
    $Seed预校准索引 = $Seed预校准索引_NS2
ENDIF

FUNC 重新计算等待参数(): INT
    RETURN 1
ENDFUNC

FUNC 记录固定延迟并开始自动乱数(): INT
    $校准成功 = 重新计算等待参数()
    RETURN $校准成功
ENDFUNC

FUNC 执行自动校准与等待更新(): INT
    IF $本轮物种命中 == 1
        PRINT 已命中目标，脚本停止
        RETURN 1
    ENDIF
    RETURN 0
ENDFUNC

FUNC 准备反查参数与输出(): INT
    RETURN 1
ENDFUNC

FUNC 读取并输出识图结果(): INT
    RETURN 1
ENDFUNC

FUNC 检查能力页(): INT
    IF $道具乱数模式 == 0 and @出闪 >= $识图阈值
        PRINT ""
        PRINT 已识别到出闪，脚本停止
        RETURN 0
    ENDIF
    RETURN 1
ENDFUNC

FUNC 检查日版能力页(): INT
    IF $道具乱数模式 == 0 and @出闪 >= $识图阈值
        PRINT 日版能力页出闪
        RETURN 0
    ENDIF
    IF @出闪遮罩 > 100
        PRINT 遮罩标签超过满分
    ENDIF
    RETURN 1
ENDFUNC

FUNC 反查校准(): INT
    IF $范围有效 == 0
        $反查准备成功 = 准备反查参数与输出()
        IF $反查准备成功 == 0
            RETURN -1
        ENDIF
    ENDIF
    RETURN 1
ENDFUNC

$校准成功 = 记录固定延迟并开始自动乱数()
WHILE $循环计数 < 1
    IF $范围有效 == 0
        $本轮流程结果 = 执行RNG启动与目标获取()
        IF $本轮流程结果 == -1
            PRINT ""
            PRINT 目标获取流程结束，停止脚本
            RETURN
        ENDIF
        $反查细分成功 = 反查校准()
        IF $反查细分成功 == -1
            PRINT 反查失败
        ENDIF
    ENDIF
    $循环计数 += 1
ENDWHILE
$能力页结果 = 检查日版能力页()
$校准成功 = 执行自动校准与等待更新()
PRINT 合成脚本结束
"#
    )
}

/// 17 号库：野生遭遇的四处出闪检测与狩猎区两处分支。
const WILD: &str = r#"# 合成测试库：野生目标
$当前全国图鉴编号 = 0
$识图阈值 = 90
$出闪后继续抓捕 = 0
$出闪检测结果 = 0
$目标全国图鉴编号 = 0

FUNC 野生遭遇检测($阶段: INT): INT
    IF $阶段 == 0
    $出闪检测结果 = CheckCaptureShiny($当前全国图鉴编号, $识图阈值)
    ELIF $阶段 == 1
    $出闪检测结果 = CheckCaptureShiny($当前全国图鉴编号, $识图阈值)
    ELIF $阶段 == 2
    $出闪检测结果 = CheckCaptureShiny($当前全国图鉴编号, $识图阈值)
    ELSE
    $出闪检测结果 = CheckCaptureShiny($当前全国图鉴编号, $识图阈值)
    ENDIF
    IF $阶段 == 9
        IF $出闪检测结果 == 1
            PRINT 狩猎区闪光抓获成功，脚本停止
            RETURN 1
        ENDIF
        PRINT 狩猎区闪光已确认，继续投球；仅在抓获成功后停止
    ENDIF
    RETURN $出闪检测结果
ENDFUNC
"#;

/// 18 号库：扔球抓捕的三处时差判闪与两处选球判断。
const CAPTURE: &str = r#"# 合成测试库：抓捕流程
$对面状态 = 1
$移动到抓捕球种 = 0
$时差出闪 = 0
$出闪检测结果 = 0
$出闪后继续抓捕 = 0
$记录出闪检测结果 = 0
$本次抓捕球种 = 0

FUNC 扔球抓捕($目标全国图鉴编号: INT): INT
    IF $对面状态 == 1
        $记录出闪检测结果 = 记录最近出闪检测($目标全国图鉴编号)
    ENDIF
    IF $时差出闪 == 1
        $记录出闪检测结果 = 记录最近出闪检测($目标全国图鉴编号)
    ENDIF
    IF $出闪检测结果 == 1
        $记录出闪检测结果 = 记录最近出闪检测($目标全国图鉴编号)
    ENDIF
                IF $移动到抓捕球种 == 0 and ($时差出闪 == 1 or $出闪检测结果 == 1)
                    PRINT 换到出闪用球
                ENDIF
                IF $移动到抓捕球种 == 1 and $出闪检测结果 == 0
                    PRINT 换回大师球
                ENDIF
    RETURN 1
ENDFUNC
"#;

/// 20 号库：出闪证据的读写与判闪。
const DETECTOR: &str = r#"# 合成测试库：出闪识别
$普通闪光目标图鉴编号 = 0
$普通非目标闪光停止 = 1
$最近出闪结果 = 0
$最近出闪图鉴编号 = 0

FUNC 清空最近出闪检测()
    $最近出闪结果 = 0
    $最近出闪图鉴编号 = 0
ENDFUNC

FUNC 记录最近出闪检测($dex: INT): INT
    $最近出闪结果 = 1
    $最近出闪图鉴编号 = $dex
    RETURN 1
ENDFUNC

FUNC 读取最近出闪检测结果(): INT
    RETURN $最近出闪结果
ENDFUNC

FUNC 读取最近出闪检测图鉴编号(): INT
    RETURN $最近出闪图鉴编号
ENDFUNC

FUNC 应用普通闪光策略($dex: INT): INT
    RETURN 0
ENDFUNC

FUNC CheckCaptureShiny($dex: INT, $阈值: INT): INT
    RETURN 0
ENDFUNC

FUNC 读取获取结果图鉴编号(): INT
    RETURN 0
ENDFUNC

FUNC 执行RNG启动与目标获取(): INT
    PRINT 合成流程：取目标
    RETURN 1
ENDFUNC
"#;

/// 4×4 的 24 位 BMP（全灰），作出闪标签的模板。
fn template_bmp() -> Vec<u8> {
    let (width, height) = (4u32, 4u32);
    let row = width * 3; // 4 像素 × 3 字节，已按 4 字节对齐
    let pixels = row * height;
    let mut data = Vec::new();
    data.extend(b"BM");
    data.extend((54 + pixels).to_le_bytes());
    data.extend([0; 4]);
    data.extend(54u32.to_le_bytes());
    data.extend(40u32.to_le_bytes());
    data.extend(width.to_le_bytes());
    data.extend(height.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(24u16.to_le_bytes());
    data.extend([0; 4]);
    data.extend(pixels.to_le_bytes());
    data.extend([0; 16]);
    data.extend(std::iter::repeat_n(128u8, pixels as usize));
    data
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// 4×4 的 RGBA PNG（不压缩的 deflate 块）：中间 2×2 不透明，四周全透明，作方法 14 的遮罩模板。
fn template_png() -> Vec<u8> {
    let size = 4u32;
    let mut raw = Vec::new();
    for y in 0..size {
        raw.push(0); // 不做行过滤
        for x in 0..size {
            let alpha = if (1..3).contains(&x) && (1..3).contains(&y) {
                255
            } else {
                0
            };
            raw.extend([200, 60, 60, alpha]);
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend((raw.len() as u16).to_le_bytes());
    zlib.extend((!(raw.len() as u16)).to_le_bytes());
    zlib.extend(&raw);
    zlib.extend(((b << 16) | a).to_be_bytes());
    let mut header = size.to_be_bytes().to_vec();
    header.extend(size.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [
        (&b"IHDR"[..], header),
        (b"IDAT", zlib),
        (b"IEND", Vec::new()),
    ] {
        png.extend((data.len() as u32).to_be_bytes());
        let mut chunk = kind.to_vec();
        chunk.extend(&data);
        png.extend(&chunk);
        png.extend(crc32(&chunk).to_be_bytes());
    }
    png
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// 在 `dir` 下写出合成脚本包：两个入口、31 个库（含 17、18、20 号）与 `ImgLabel/出闪.IL`。
pub fn write_synthetic_package(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir.join("lib"))?;
    fs::create_dir_all(dir.join("ImgLabel"))?;
    fs::write(dir.join(Entry::Formal.file_name()), entry("正式版"))?;
    fs::write(dir.join(Entry::Timeline.file_name()), entry("时间轴版"))?;
    for (name, text) in LIB_FILES.iter().zip([WILD, CAPTURE, DETECTOR]) {
        fs::write(dir.join(name), text)?;
    }
    for index in 0..EXPECTED_SCRIPT_FILE_COUNT - 2 - LIB_FILES.len() {
        let name = format!("lib/{:02}_合成占位.ecs", 30 + index);
        fs::write(
            dir.join(name),
            format!("# 合成测试库 {index}\n$合成占位 = {index}\n"),
        )?;
    }
    let label = format!(
        r#"{{"name":"出闪","searchMethod":1,"ImgBase64":"{}","RangeX":100,"RangeY":100,"RangeWidth":40,"RangeHeight":40,"TargetX":110,"TargetY":110,"TargetWidth":4,"TargetHeight":4,"matchDegree":90.0}}"#,
        base64(&template_bmp())
    );
    fs::write(dir.join("ImgLabel/出闪.IL"), label)?;
    let masked = format!(
        r#"{{"name":"出闪遮罩","searchMethod":14,"ImgBase64":"{}","RangeX":200,"RangeY":200,"RangeWidth":40,"RangeHeight":40,"TargetX":210,"TargetY":210,"TargetWidth":4,"TargetHeight":4,"matchDegree":90.0}}"#,
        base64(&template_png())
    );
    fs::write(dir.join("ImgLabel/出闪遮罩.IL"), masked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        package::{inspect_package, script_corpus},
        precalibration::{Context, FrameScope},
        project::{PlanSummary, RunOptions, project_texts},
    };

    #[test]
    fn crc_matches_the_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    fn wild() -> PlanSummary {
        PlanSummary {
            game: "fr_nx".into(),
            method: "All Wild Methods".into(),
            category: "Grass".into(),
            location: "Cerulean Cave 1F".into(),
            species_id: 42,
            seed: "7422".into(),
            advances: 25296,
            seed_mode: 0,
            can_start: true,
            route_summary: String::new(),
        }
    }

    /// 合成包通过检查，野生与定点可抓捕两类方案、两个入口、开关预校准都能走完全部补丁。
    #[test]
    fn synthetic_package_passes_inspection_and_every_patch() {
        let dir = std::env::temp_dir().join(format!("frlg-testkit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        write_synthetic_package(&dir).unwrap();
        let info = inspect_package(&dir);
        assert_eq!(info.problem, None);
        assert_eq!(
            script_corpus(&dir).unwrap().count,
            EXPECTED_SCRIPT_FILE_COUNT
        );
        let mewtwo = PlanSummary {
            method: "Static 1".into(),
            category: "Legend".into(),
            location: String::new(),
            species_id: 150,
            ..wild()
        };
        for entry in [Entry::Formal, Entry::Timeline] {
            for plan in [wild(), mewtwo.clone()] {
                for update in [false, true] {
                    let options = RunOptions {
                        update_precalibration: update,
                        ..RunOptions::default()
                    };
                    let context = Context::for_run(&plan, &options, entry).unwrap();
                    let scope = FrameScope::for_run(&options).unwrap();
                    let texts = project_texts(
                        &dir,
                        entry,
                        &plan,
                        &options,
                        update.then_some((&context, &scope, None)),
                    )
                    .unwrap_or_else(|error| {
                        panic!("{entry:?} {} {update}: {error}", plan.species_id)
                    });
                    assert_eq!(texts.target_shiny.is_some(), update);
                    assert!(!texts.overrides.is_empty());
                }
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
