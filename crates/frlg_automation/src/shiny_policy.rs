//! 战斗、时差与能力页三处出闪证据共用的闪光策略（FR-14、FR-19）。
//!
//! 移植自归档版 auto-poke-rng `8bf1096` 的 `runtime/python/frlg_execution.py`
//! `add_summary_shiny_actions` 与 `runtime/python/frlg_shiny_policy.py`
//! `configure_shiny_policy`。两段都是本应用自己写的补丁（清单标为 `application_authored`），
//! 不含原版脚本文本：只在用户安装的 0.0.3 脚本包上按已审计的锚点插入几行判断。
//!
//! 0.0.3 脚本包本身的问题：
//! - 18 号库「时差检测」命中后只看「出闪后继续抓捕」，不看「非目标闪光时停止」，也不录像；
//! - 选球处「时差出闪」先按 DOWN 选抓捕球，紧接着「精灵出闪为 0」又按 UP 回到大师球；
//! - 17 号库关闭「出闪后继续抓捕」时，非目标闪光即使关闭「非目标闪光时停止」也直接退出。
//!
//! 补丁让三处证据都走 20 号库的同一份判断：非目标且关闭停止时继续抓捕并用大师球位，
//! 其余按原开关；选球只算一次。

use regex::Regex;

/// 写进 `plan.json` 的策略名，与归档版相同。
pub const POLICY: &str = "GUI_NON_TARGET_SHINY_POLICY_V2";

/// 野生路线补丁改写的三个库文件（相对工程目录）。
pub const LIB_FILES: [&str; 3] = [
    "lib/17_获取_野生目标.ecs",
    "lib/18_获取_抓捕流程.ecs",
    "lib/20_识图_抓捕对象名称识别.ecs",
];

/// 主脚本中每轮取目标的唯一入口。
pub const ATTEMPT: &str = "        $本轮流程结果 = 执行RNG启动与目标获取()";
/// 每轮开始清空上一轮的出闪证据。
pub const RESET: &str = "        CALL 清空最近出闪检测\n";
/// 普通与日版能力页各一处的出闪判断。
const SUMMARY_SHINY: &str = "    IF $道具乱数模式 == 0 and @出闪 >= $识图阈值\n";
/// 能力页确认出闪后调用的函数名。
pub const SUMMARY_ACTION: &str = "处理能力页出闪";

/// 读取 ECS 文本：去掉 BOM，换行统一为 LF（与归档版 Python 的 `utf-8-sig` 通用换行读取相同）。
pub fn normalize(text: &str) -> String {
    text.trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn replace_audited(
    text: &str,
    old: &str,
    new: &str,
    count: usize,
    what: &str,
) -> Result<String, String> {
    if text.matches(old).count() != count {
        return Err(format!("火叶闪光策略缺少已审计的{what}"));
    }
    Ok(text.replace(old, new))
}

/// 能力页首次确认出闪时记录证据并套用闪光策略（归档版 `add_summary_shiny_actions`）。
///
/// 战斗中已记录同一只时不再重复录像。`extra` 是额外要调用的成功动作（每行一条完整语句，
/// 不带缩进），例如目标出闪预校准；`after` 在去重判断之外执行，不论战斗中是否已记录。
pub fn add_summary_shiny_actions(text: &str, after: &[String]) -> Result<String, String> {
    if text.matches(ATTEMPT).count() != 1 {
        return Err("火叶模板缺少唯一目标获取入口，无法重置能力页出闪证据".into());
    }
    let mut text = text.to_owned();
    if !text.contains(&format!("{RESET}{ATTEMPT}")) {
        text = text.replacen(ATTEMPT, &format!("{RESET}{ATTEMPT}"), 1);
    }
    if text.matches(SUMMARY_SHINY).count() != 2 {
        return Err("火叶模板缺少已审计的普通／日版能力页出闪入口".into());
    }
    text = text.replace(
        SUMMARY_SHINY,
        &format!("{SUMMARY_SHINY}        CALL {SUMMARY_ACTION}\n"),
    );
    // 归档版另会调用图鉴登记的成功动作；本应用不生成该函数，存在才调用的规则保持不变。
    let actions: String = ["记录图鉴目标出闪"]
        .iter()
        .filter(|name| text.contains(&format!("\nFUNC {name}\n")))
        .map(|name| format!("        CALL {name}\n"))
        .collect();
    let after: String = after.iter().map(|line| format!("    {line}\n")).collect();
    text.push_str(&format!(
        "\n\nFUNC {SUMMARY_ACTION}\n    IF 读取最近出闪检测结果() != 1 or 读取最近出闪检测图鉴编号() != $目标全国图鉴编号\n        $能力页出闪记录 = 记录最近出闪检测($目标全国图鉴编号)\n        $能力页闪光策略 = 应用普通闪光策略($目标全国图鉴编号)\n{actions}    ENDIF\n{after}ENDFUNC\n"
    ));
    Ok(text)
}

const DETECTOR_FUNCS: &str = "

FUNC 普通闪光继续抓捕($dex: INT, $原继续抓捕: INT): INT
    IF $普通闪光目标图鉴编号 > 0 and $dex != $普通闪光目标图鉴编号 and $普通非目标闪光停止 == 0
        RETURN 1
    ENDIF
    RETURN $原继续抓捕
ENDFUNC

FUNC 普通闪光抓捕球种($dex: INT, $时差出闪: INT, $精灵出闪: INT): INT
    IF $普通闪光目标图鉴编号 > 0 and $dex != $普通闪光目标图鉴编号 and $普通非目标闪光停止 == 0
        RETURN 0
    ENDIF
    IF $时差出闪 == 1 or $精灵出闪 == 1
        RETURN 1
    ENDIF
    RETURN 0
ENDFUNC
";

const SUMMARY_FUNCS: &str = "

FUNC 非目标闪光允许重读(): INT
    IF $遭遇类型 == 2 and $本轮物种命中 == 0 and $非目标闪光停止 == 0 and 读取最近出闪检测结果() == 1 and 读取最近出闪检测图鉴编号() == $目标全国图鉴编号
        RETURN 1
    ENDIF
    RETURN 0
ENDFUNC

FUNC 准备反查并重读非目标闪光(): INT
    $重读准备结果 = 准备反查参数与输出()
    IF $重读准备结果 != 0 or $范围有效 != 0 or 非目标闪光允许重读() == 0
        RETURN $重读准备结果
    ENDIF
    $重读前等级 = $等级
    FOR $能力重读次数 = 1 TO 2
        PRINT 非目标闪光能力值不合法，重新读取第 & $能力重读次数 & \" 次\"
        LEFT
        1000
        $能力重读结果 = 读取并输出识图结果()
        IF $能力重读结果 == 0 or $等级 != $重读前等级
            RETURN 4
        ENDIF
        $重读准备结果 = 准备反查参数与输出()
        IF $重读准备结果 != 0
            RETURN $重读准备结果
        ENDIF
    NEXT
    RETURN 4
ENDFUNC
";

/// 野生路线的闪光策略补丁结果：主脚本与 [`LIB_FILES`] 同序的三个库文件，均为 LF、无 BOM。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patched {
    pub main: String,
    pub libs: [String; 3],
}

/// 定点可抓捕路线（超梦等 [`crate::project::CAPTURE_REQUIREMENT_SPECIES`]）只改写的两个库文件。
pub const CAPTURE_LIB_FILES: [&str; 2] = [LIB_FILES[1], LIB_FILES[2]];

/// 18 号库 `扔球抓捕` 的时差判闪与选球补丁，以及它依赖的 20 号库判断函数（FR-14、FR-26）。
///
/// 野生与定点可抓捕路线都经 `扔球抓捕` 投球，补丁对两者相同：时差证据同样走录像与
/// 非目标停机判断，选球只算一次。`libs` 为脚本包原样的 18、20 号库，返回 LF、无 BOM 的两份文本。
pub fn configure_capture(libs: [&str; 2]) -> Result<[String; 2], String> {
    let [capture, detector] = libs.map(normalize);
    let detector = detector + DETECTOR_FUNCS;

    // 时差检测可能补上精灵图漏判的闪光（麻痹、点到为止时也一样），对实际抓到的图鉴套用两个开关。
    let timing =
        Regex::new(r"(?m)^( +)\$记录出闪检测结果 = 记录最近出闪检测\(\$目标全国图鉴编号\)$")
            .expect("正则有效");
    let count = timing.find_iter(&capture).count();
    if count != 3 {
        return Err("火叶闪光策略缺少已审计的抓捕时差检测入口".into());
    }
    let mut capture = timing
        .replace_all(&capture, |caps: &regex::Captures| {
            let indent = &caps[1];
            let lines = [
                "IF 应用普通闪光策略($目标全国图鉴编号) == 2",
                "    RETURN -1",
                "ENDIF",
                "$出闪后继续抓捕 = 普通闪光继续抓捕($目标全国图鉴编号, $出闪后继续抓捕)",
            ];
            let mut out = caps[0].to_owned();
            for line in lines {
                out.push('\n');
                out.push_str(indent);
                out.push_str(line);
            }
            out
        })
        .into_owned();
    // 相邻函数通过对战状态传递时差结果，原生解释器需要显式的共享声明。
    if !Regex::new(r"(?m)^\$对面状态\s*=")
        .expect("正则有效")
        .is_match(&capture)
    {
        capture.insert_str(0, "$对面状态 = 1\n");
    }
    // 球袋第 0 格为大师球，第 1 格为目标出闪用球。两种证据只算一次球位，
    // 避免只有时差判闪时先 DOWN 又立刻 UP。
    capture = replace_audited(
        &capture,
        "                IF $移动到抓捕球种 == 0 and ($时差出闪 == 1 or $出闪检测结果 == 1)",
        "                $本次抓捕球种 = 普通闪光抓捕球种($目标全国图鉴编号, $时差出闪, $出闪检测结果)\n                IF $移动到抓捕球种 == 0 and $本次抓捕球种 == 1",
        1,
        "抓捕选球入口",
    )?;
    capture = replace_audited(
        &capture,
        "                IF $移动到抓捕球种 == 1 and $出闪检测结果 == 0",
        "                IF $移动到抓捕球种 == 1 and $本次抓捕球种 == 0",
        1,
        "抓捕选球恢复入口",
    )?;

    Ok([capture, detector])
}

/// 归档版 `configure_shiny_policy`，用于野生路线：在 [`configure_capture`] 之外再改写
/// 17 号库的遭遇判断和入口的能力页分支。孵蛋保留自己的停止规则。
///
/// `main` 须已经过 [`add_summary_shiny_actions`]；`libs` 为脚本包原样的 17、18、20 号库。
pub fn configure_wild(main: &str, libs: [&str; 3]) -> Result<Patched, String> {
    let [capture, detector] = configure_capture([libs[1], libs[2]])?;
    let wild = normalize(libs[0]);
    let mut summary = normalize(main);
    let encounter = "    $出闪检测结果 = CheckCaptureShiny($当前全国图鉴编号, $识图阈值)\n";
    let mut wild = replace_audited(
        &wild,
        encounter,
        &format!(
            "{encounter}    $出闪后继续抓捕 = 普通闪光继续抓捕($当前全国图鉴编号, $出闪后继续抓捕)\n"
        ),
        4,
        "野生出闪检测入口",
    )?;
    wild = replace_audited(
        &wild,
        "        IF $出闪检测结果 == 1\n            PRINT 狩猎区闪光抓获成功，脚本停止",
        "        IF $出闪检测结果 == 1 and $当前全国图鉴编号 == $目标全国图鉴编号\n            PRINT 狩猎区闪光抓获成功，脚本停止",
        1,
        "狩猎区抓获后分支",
    )?;
    wild = replace_audited(
        &wild,
        "        PRINT 狩猎区闪光已确认，继续投球；仅在抓获成功后停止",
        "        IF $当前全国图鉴编号 == $目标全国图鉴编号\n            PRINT 狩猎区闪光已确认，继续投球；仅在抓获成功后停止\n        ELSE\n            PRINT 非目标闪光，按配置继续投球和后续流程\n        ENDIF",
        1,
        "狩猎区闪光提示",
    )?;

    // 为校准抓下的非目标闪光，在能力页也按开关继续；目标命中标记不随图鉴同步改变。
    summary = replace_audited(
        &summary,
        "    IF $道具乱数模式 == 0 and @出闪 >= $识图阈值\n        CALL 处理能力页出闪\n        PRINT \"\"\n        PRINT 已识别到出闪，脚本停止\n        RETURN 0\n    ENDIF",
        "    IF $道具乱数模式 == 0 and @出闪 >= $识图阈值\n        CALL 处理能力页出闪\n        IF $遭遇类型 == 2 and $本轮物种命中 == 0 and $非目标闪光停止 == 0\n            PRINT 非目标闪光能力页，按配置继续反查校准\n        ELSE\n            PRINT \"\"\n            PRINT 已识别到出闪，脚本停止\n            RETURN 0\n        ENDIF\n    ENDIF",
        1,
        "能力页出闪分支",
    )?;
    // 非目标闪光的能力值读错时最多重读两次；仍不合法则本轮不校准，保留现有等待值进入下一轮。
    summary = replace_audited(
        &summary,
        "        $反查准备成功 = 准备反查参数与输出()\n        IF $反查准备成功 == 0\n            RETURN -1\n        ENDIF",
        "        $反查准备成功 = 准备反查并重读非目标闪光()\n        IF $反查准备成功 == 4\n            RETURN 4\n        ENDIF\n        IF $反查准备成功 == 0\n            RETURN -1\n        ENDIF",
        1,
        "非目标闪光反查准备入口",
    )?;
    summary = replace_audited(
        &summary,
        "        IF $反查细分成功 == -1\n",
        "        IF $反查细分成功 == 4\n            PRINT 非目标闪光能力值仍不合法，本轮不校准，继续下一轮\n            $循环计数 += 1\n            BREAK\n        ENDIF\n        IF $反查细分成功 == -1\n",
        1,
        "非目标闪光异常轮次出口",
    )?;
    summary.push_str(SUMMARY_FUNCS);
    Ok(Patched {
        main: summary,
        libs: [wild, capture, detector],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_anchors_are_rejected_instead_of_guessed() {
        assert!(add_summary_shiny_actions("no attempt", &[]).is_err());
        let one_summary = format!("{ATTEMPT}\n{SUMMARY_SHINY}");
        assert!(add_summary_shiny_actions(&one_summary, &[]).is_err());
        assert!(configure_wild("", ["", "", ""]).is_err());
    }

    #[test]
    fn summary_actions_reset_evidence_once_and_append_after_lines() {
        let text = format!("{ATTEMPT}\n{SUMMARY_SHINY}x\n{SUMMARY_SHINY}y\n");
        let out = add_summary_shiny_actions(&text, &["CALL 甲".into()]).unwrap();
        assert_eq!(out.matches(RESET).count(), 1);
        assert_eq!(out.matches("        CALL 处理能力页出闪\n").count(), 2);
        assert!(out.ends_with("    ENDIF\n    CALL 甲\nENDFUNC\n"));
        // 已有重置时不再插入第二次。
        let again = add_summary_shiny_actions(&format!("{RESET}{text}"), &[]).unwrap();
        assert_eq!(again.matches(RESET).count(), 1);
    }

    #[test]
    fn normalize_strips_bom_and_crlf() {
        assert_eq!(normalize("\u{feff}a\r\nb\rc\n"), "a\nb\nc\n");
    }
}
