//! SPEC-05/09：自动任务在测种前冻结脚本。这里只检查编译时已有的类型，
//! 不执行指令、读取设备或按玩家的循环次数展开，编辑器仍可保存和检查未完成的脚本。

use super::{
    Elements, Initial, Op, ScriptError, ScriptProgram, Value, assignment, expr, head, loop_range,
};
use Initial::{Array, DynamicBool, DynamicDouble, DynamicInt, Known, Text};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

// SPEC-05：None 表示此处没有静态类型证据。与入口声明复用 Initial 的数组、拼接和切片，
// 只保留下标及空指针检查需要的确定值，不展开循环、不执行调用或据此判断运行必然成功。
type Operand = Option<Initial>;
const UNKNOWN: &str = "?";
fn kind(value: &Operand) -> &'static str {
    match value {
        Some(Known(Value::Bool(_)) | DynamicBool) => "BOOL",
        Some(Known(Value::Int(_)) | DynamicInt) => "INT",
        Some(Known(Value::Double(_)) | DynamicDouble) => "DOUBLE",
        Some(Known(Value::Array(_)) | Array(..)) => "ARRAY",
        Some(Known(Value::Text(_)) | Text(_)) => "STRING",
        Some(Known(Value::Void)) => "VOID",
        Some(Known(Value::Pointer(_))) => "PTR",
        None => UNKNOWN,
    }
}

fn declared(ty: &str) -> Initial {
    match ty {
        "BOOL" => DynamicBool,
        "INT" => DynamicInt,
        "DOUBLE" => DynamicDouble,
        "STRING" => Text(None),
        "VOID" => Known(Value::Void),
        "PTR" => Known(Value::Pointer(0)),
        _ => Array(None, Rc::new(Elements::Dynamic(None))),
    }
}

// SPEC-05：同型数组即使下标运行时才知道，也不会把 BOOL 变成时长。异型拼接则不能拿
// 第一项推断实际元素。共享的拼接节点只访问一次，避免 $表=$表+$表 展开成指数个元素。
fn common_element(array: &Initial) -> Operand {
    if array.text() {
        return Some(Text(None));
    }
    let mut pending = vec![array];
    let mut seen = BTreeSet::new();
    let mut element = None;
    while let Some(part) = pending.pop() {
        if let Array(_, data) = part {
            if !seen.insert(Rc::as_ptr(data)) {
                continue;
            }
            match data.as_ref() {
                Elements::Join(_, a, b) => {
                    pending.extend([a, b]);
                    continue;
                }
                Elements::Slice(a, _) => {
                    pending.push(a);
                    continue;
                }
                _ => {}
            }
        }
        let first = part.element(0)?;
        if element
            .as_ref()
            .is_some_and(|prior: &Initial| !prior.same_type(&first))
        {
            return None;
        }
        element = Some(first);
    }
    element.as_ref()?;
    Some(declared(kind(&element)))
}

// SPEC-05：入口也支持不同数值类型比较、异型数组拼接。未知类型不假定为整数。
fn binary(op: &str, a: Operand, b: Operand) -> Result<Operand, String> {
    let (left, right) = (kind(&a), kind(&b));
    let numeric = matches!(left, "INT" | "DOUBLE") && matches!(right, "INT" | "DOUBLE");
    Ok(Some(match op {
        "==" | "!=" => DynamicBool,
        "&" if left == "STRING" || right == "STRING" => Text(None),
        _ if a.is_none() || b.is_none() => return Ok(None),
        "<" | "<=" | ">" | ">=" if numeric || left == "STRING" && right == left => DynamicBool,
        "+" if left == "ARRAY" && right == left => {
            let (a, b) = (a.unwrap(), b.unwrap());
            // SPEC-05：动态切片可能为空。找不到拼接分界时只有两侧同型才能预判时长类型。
            if matches!(a, Array(None, _)) || matches!(b, Array(None, _)) {
                let common = common_element(&a)
                    .filter(|x| common_element(&b).is_some_and(|y| x.same_type(&y)));
                Array(None, Rc::new(Elements::Dynamic(common)))
            } else {
                return Ok(a.binary(op, b, false));
            }
        }
        "+" if left == "STRING" && right == left => Text(None),
        // SPEC-05：1+0 和局部整数下标都要能选到拼接后的第二项。除零仍在运行期报告。
        _ if left == "INT" && right == left => match (a, b) {
            (Some(Known(x)), Some(Known(y))) => expr::binary(op, x, y).map_or(DynamicInt, Known),
            _ => DynamicInt,
        },
        "+" | "-" | "*" | "/" if numeric => DynamicDouble,
        _ => return Err(format!("运算符 {op} 不支持 {left} 和 {right}")),
    }))
}

// SPEC-05：区分未执行、分支可能执行和确定顺序执行，不能用可能跳过的声明覆盖外层变量。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Skipped,
    Conditional,
    Direct,
}

impl ScriptProgram {
    // SPEC-05：切换页码的循环可让同一个下标在两个值间交替。仅对正文恰好一条、只读自身
    // 的纯赋值证明不动点或两步回到原值。工作量与循环次数无关，不能证明时保留动态类型。
    fn repeated_index(&self, pc: usize, name: &str, old: &Operand) -> Operand {
        let ins = &self.code[pc];
        let addr = &ins.address;
        let Some(Known(Value::Int(start))) = old else {
            return None;
        };
        if addr.len() != 4 || addr[3] != 0 || self.code[pc + 1].address != addr[..2] {
            return None;
        }
        let (op, count) = head(&self.signatures[&addr[..2]]);
        if op != "FOR"
            || self.code[pc - ins.phase..pc].iter().any(|i| match &i.op {
                Op::Read(key) => key != name,
                Op::Call(..) => true,
                _ => false,
            })
        {
            return None;
        }
        let count = count.parse::<i32>().ok()?;
        let (_, "=", text) = assignment(&self.signatures[addr])? else {
            return None;
        };
        let rhs = expr::parse(text).ok()?;
        let next = |value| {
            let vars = BTreeMap::from([(self.variable_key(addr, name), Known(Value::Int(value)))]);
            let Known(Value::Int(n)) = self.initial_value(rhs.clone(), &vars, false, addr, None)?
            else {
                return None;
            };
            Some(n)
        };
        let first = next(*start)?;
        let second = next(first)?;
        if second != first && second != *start {
            return None;
        }
        Some(Known(Value::Int(if count % 2 == 0 {
            second
        } else {
            first
        })))
    }

    // SPEC-30：数组签名只保证值是数组，解释器不转换实际元素。直接返回常量表时
    // 可在调用处取到元素类型。依赖实参、外部读数或分支的返回值不从签名猜测。
    fn returned_array(&self, entry: usize) -> Operand {
        let line = self.code.get(entry + 1)?;
        let (op, text) = head(self.signatures.get(&line.address)?);
        if op != "RETURN"
            || self.code[entry + 1..]
                .iter()
                .take_while(|i| i.address == line.address)
                .any(|i| match &i.op {
                    // SPEC-05：直接对常量表取长度或追加元素不执行用户代码，可以保留实际元素类型。
                    Op::Call(name, _) => {
                        !name.eq_ignore_ascii_case("APPEND") && !name.eq_ignore_ascii_case("LEN")
                    }
                    Op::Read(_) => true,
                    _ => false,
                })
        {
            return None;
        }
        self.initial_value(
            expr::parse(text).ok()?,
            &BTreeMap::new(),
            false,
            &line.address,
            None,
        )
    }

    // SPEC-05：有返回类型的函数可能绕过 RETURN，解释器在函数尾才发现类型不符。
    // 顺序检查每条指令一次。遇到回边仅考虑退出，首轮已覆盖循环体内所有可能分支。
    // 空循环、BREAK 后及未选分支中的赋值不改变外层实际类型。
    fn automation_reach(&self) -> Vec<Reach> {
        use Reach::{Conditional, Direct, Skipped};
        let mut reach = vec![Skipped; self.code.len() + 1];
        reach[0] = Direct;
        for f in self.functions.values() {
            reach[f.entry] = Direct;
        }
        let mut uncertain_until = 0;
        for (pc, ins) in self.code.iter().enumerate() {
            if reach[pc] == Skipped {
                continue;
            }
            if pc < uncertain_until {
                reach[pc] = Conditional;
            }
            // SPEC-05：只折叠完全由常量组成的条件，不能把未赋值按零处理，或代入任务默认参数。
            let constant = |text: &str| {
                if self.code[pc - ins.phase..pc]
                    .iter()
                    .any(|i| matches!(i.op, Op::Read(_) | Op::Call(..)))
                {
                    return None;
                }
                self.initial_value(
                    expr::parse(text).ok()?,
                    &BTreeMap::new(),
                    false,
                    &ins.address,
                    None,
                )
            };
            let (target, jump) = match &ins.op {
                Op::Halt | Op::Return => continue,
                Op::Jump(to) if *to < pc => {
                    // 计次 FOR 首轮确定进入时，只有跑到 NEXT 的路径还需要考虑正常退出。
                    if let Op::LoopTest { target, .. } = self.code[to + 1].op {
                        reach[target] = Direct;
                    }
                    continue;
                }
                Op::Jump(to) => (*to, Some(true)),
                Op::Branch { target, truth } => (
                    *target,
                    self.literal_branch(pc).or_else(|| {
                        // 短路跳往布尔常量。仅最终条件能用整条 IF 或 WHILE 表达式判断去向。
                        if !matches!(self.code[*target].op, Op::Mark) {
                            return None;
                        }
                        let test = self
                            .while_test(ins)
                            .unwrap_or(&self.signatures[&ins.address]);
                        Some(constant(test)?.truth()? == *truth)
                    }),
                ),
                Op::LoopTest { owner, target } => {
                    let (_, test) = head(&self.signatures[owner]);
                    let (start, end, step) =
                        loop_range(test).map_or(("1", test, "1"), |(_, bounds)| bounds);
                    let empty = match (constant(start), constant(end), constant(step)) {
                        (
                            Some(Known(Value::Int(a))),
                            Some(Known(Value::Int(b))),
                            Some(Known(Value::Int(s))),
                        ) if s != 0 => Some(if s > 0 { a > b } else { a < b }),
                        _ => None,
                    };
                    (*target, empty)
                }
                _ => {
                    reach[pc + 1] = Direct;
                    continue;
                }
            };
            if jump != Some(true) {
                reach[pc + 1] = Direct;
            }
            if jump != Some(false) {
                reach[target] = Direct;
                if jump.is_none() || reach[pc] == Conditional {
                    uncertain_until = uncertain_until.max(target);
                }
            }
        }
        reach
    }

    /// 按原版检查自动脚本中可确定的循环次数、上下界、步长及动作毫秒数等类型。
    /// `inputs` 是按实际模式另行校验的入口参数名。只读，不代入任务注入值。
    /// 循环计数器、只读常量、返回路径或操作数冲突时返回源文件与行号。
    pub fn validate_automation_types(&self, inputs: &[&str]) -> Result<(), ScriptError> {
        // SPEC-30：地址前缀区分函数、分支和计数器。入口和库按定义处区分单 $，
        // 与解释器相同，形参与计数器只在正文里遮蔽同名外层变量。
        let reach = self.automation_reach();
        let mut counters = BTreeSet::new();
        let mut assigned = BTreeMap::new();
        let mut repeated = BTreeSet::new();
        let mut root_writes = BTreeMap::new();
        let mut direct_calls = BTreeMap::new();
        let mut symbols = BTreeMap::new();
        let mut calls = BTreeMap::new();
        let mut written = BTreeSet::new();
        for (pc, ins) in self.code.iter().enumerate() {
            match &ins.op {
                Op::Call(name, _) => {
                    *calls.entry(name).or_insert(0usize) += 1;
                    if !self.in_function(&ins.address) {
                        direct_calls.insert(name, pc);
                    }
                }
                Op::Set(name) => {
                    let key = self.variable_key(&ins.address, name.as_str());
                    *assigned.entry(key).or_insert(0usize) += 1;
                    if self.in_function(&ins.address) {
                        written.insert(key);
                    } else if reach[pc] == Reach::Direct {
                        root_writes.entry(key).or_insert(pc);
                    }
                    // SPEC-05：反复改写的下标或数组不能沿用首轮的值，单次 FOR 仍可按顺序推断。
                    for depth in (2..ins.address.len()).step_by(2) {
                        let (op, test) = head(&self.signatures[&ins.address[..depth]]);
                        if op == "WHILE" || op == "FOR" && test != "1" {
                            repeated.insert((&ins.address[..depth], key));
                        }
                    }
                }
                _ => {}
            }
        }
        let mut returns = BTreeMap::new();
        let mut arrays = BTreeMap::new();
        for (name, f) in &self.functions {
            // SPEC-05：EXTERN 没有本地函数体，STRING 允许运行时的文本转换。
            // 函数尾的隐式 VOID 与显式 RETURN 共用解释器，不能用签名假定每条路径都返回了值。
            if calls.contains_key(name)
                && f.external_module.is_none()
                && !matches!(f.returns.as_str(), "VOID" | "STRING")
            {
                let Op::Jump(end) = self.code[f.entry - 1].op else {
                    unreachable!()
                };
                if reach[end - 1] != Reach::Skipped {
                    return Err(ScriptError::new(
                        "SCRIPT_COMPILE",
                        format!("函数 {name} 并非所有路径都返回 {} 值", f.returns),
                        &self.code[f.entry].location,
                    ));
                }
            }
            // SPEC-30：同一函数可能被大量调用，常量表只解析一次并共享，不能反复展开。
            if f.returns.ends_with("[]")
                && f.external_module.is_none()
                && let Some(array) = self.returned_array(f.entry)
            {
                arrays.insert(f.entry, array);
            }
            let owner = self.code[f.entry].address.as_slice();
            let site = direct_calls.get(name).copied().filter(|_| calls[name] == 1);
            returns.insert(owner, (f.returns.as_str(), site));
            for (name, kind) in &f.parameters {
                symbols.insert(
                    (owner, self.variable_key(owner, name.as_str())),
                    Some(declared(kind)),
                );
            }
        }
        let mut stack: Vec<Operand> = Vec::new();
        // SPEC-05：函数可以写在根变量的声明之前。先绑定顶层和各分支，再检查函数体。
        for body in [false, true] {
            let mut skip_until = 0;
            for (pc, ins) in self.code.iter().enumerate() {
                let addr = ins.address.as_slice();
                if pc < skip_until || self.in_function(addr) != body {
                    continue;
                }
                if ins.phase == 0 {
                    stack.clear();
                }
                let error = |msg| ScriptError::new("SCRIPT_COMPILE", msg, &ins.location);
                let integer = |ty: &str| {
                    if matches!(ty, "INT" | UNKNOWN) {
                        Ok(())
                    } else {
                        Err(error(format!("表达式需要整数，实际为 {ty}")))
                    }
                };
                let check = |expected: &str, value: &Operand| {
                    let actual = kind(value);
                    match expected {
                        "INT" => integer(actual),
                        "STRING" | "VOID" => Ok(()),
                        // SPEC-05/30：解释器只允许整数零作为空指针。动态整数留待实际调用时检查。
                        "PTR" if matches!(value,Some(Known(Value::Int(n))) if *n!=0) => {
                            Err(error("PTR 仅接受空指针整数 0".into()))
                        }
                        "PTR" if actual == "INT" => Ok(()),
                        _ if actual == UNKNOWN
                            || expected == actual
                            || expected.ends_with("[]") && actual == "ARRAY" =>
                        {
                            Ok(())
                        }
                        _ => Err(error(format!("需要 {expected} 类型，实际为 {actual}"))),
                    }
                };
                let in_repeat = |key| {
                    (2..addr.len())
                        .step_by(2)
                        .any(|depth| repeated.contains(&(&addr[..depth], key)))
                };
                let binding = |key| {
                    (0..addr.len()).rev().find_map(|i| {
                        let owner = &addr[..i];
                        // SPEC-30：函数在根声明前被调用时，同名单次写入属于调用帧，不能与后来的根值冲突。
                        if i == 0
                            && body
                            && let Some(site) = returns[&addr[..2]].1
                            && root_writes.get(&key).is_some_and(|first| *first > site)
                        {
                            return None;
                        }
                        symbols.get(&(owner, key)).map(|kind| (owner, kind.clone()))
                    })
                };
                let result = match &ins.op {
                    Op::Push(v) => Some(Known(v.clone())),
                    Op::Read(name)
                        if name.starts_with('@') || name.eq_ignore_ascii_case("$$TIME") =>
                    {
                        Some(DynamicInt)
                    }
                    Op::Read(name) => {
                        let key = self.variable_key(addr, name.as_str());
                        // SPEC-30：从未有赋值来源的变量在 Rust 中读作整数零。可能来自别的分支时仍保留未知。
                        if !assigned.contains_key(&key) && binding(key).is_none() {
                            stack.push(Some(DynamicInt));
                            continue;
                        }
                        // SPEC-30：函数可能重写根数组。调用帧本地新建的表不受其他函数同名赋值影响。
                        binding(key).and_then(|(owner, v)| {
                            // SPEC-05：函数可能在计数器遮蔽根变量时调用，不能代入主流程最后的下标。
                            // 没有重写的根表仍保留元素类型，函数内读取其布尔元素不能被准许用作次数。
                            let stable_array =
                                kind(&v) == "ARRAY" && assigned.get(&key) == Some(&1);
                            if in_repeat(key)
                                || owner.is_empty()
                                    && (written.contains(&key) || body && !stable_array)
                            {
                                v.as_ref().map(|_| declared(kind(&v)))
                            } else {
                                v
                            }
                        })
                    }
                    Op::Set(name) => {
                        let value = stack.pop().unwrap();
                        let key = self.variable_key(addr, name.as_str());
                        let input = !key.0 && inputs.contains(&name.as_str());
                        if reach[pc] == Reach::Skipped {
                            // 未选分支自身仍按原版检查类型，其赋值不能改写已选分支的值。
                            if addr.len() > 2 {
                                symbols.insert((&addr[..addr.len() - 1], key), value);
                            }
                            continue;
                        }
                        if let Some((owner, previous)) = binding(key) {
                            // SPEC-05/09：在循环体内重写计数器或再次定义普通常量必然失败。
                            // 覆盖参数的唯一性由实际启用的槽单独判定，不能拦截未启用的瞬移槽。
                            if counters.contains(&(owner, key)) || name.starts_with('_') && !input {
                                return Err(error(format!("变量 {name} 是只读的")));
                            }
                            let (before, after) = (kind(&previous), kind(&value));
                            // SPEC-05：整表重写、字符串长度变化或下标重新赋值，均不能沿用之前的值。
                            if (before == after || after == UNKNOWN)
                                && matches!(before, "ARRAY" | "INT" | "STRING")
                            {
                                symbols.insert(
                                    (owner, key),
                                    if reach[pc] == Reach::Direct && !input && in_repeat(key) {
                                        self.repeated_index(pc, name, &previous)
                                            .or_else(|| Some(declared(before)))
                                    } else if reach[pc] == Reach::Direct && !input {
                                        value
                                    } else {
                                        Some(declared(before))
                                    },
                                );
                            } else if before != after
                                && before != UNKNOWN
                                && after != UNKNOWN
                                && !input
                            {
                                // SPEC-09：入口开关由对应模式校验。未启用的开关不能阻止其他模式启动。
                                return Err(error(format!(
                                    "不能把 {after} 赋给 {before} 变量 {name}"
                                )));
                            }
                        } else {
                            // SPEC-30：WHILE 与外层共享作用域，只有 IF 分支、FOR 和函数会新建局部作用域。
                            let mut depth = addr.len() - 2;
                            // SPEC-05/30：运行期只有函数建立调用帧。必经分支中新建的变量在
                            // ENDIF 后仍是原类型。条件未知时按词法范围检查，不能覆盖外层。
                            if reach[pc] == Reach::Direct {
                                depth = if body { 2 } else { 0 };
                            }
                            while depth != 0
                                && self.signatures[&addr[..depth]]
                                    .split_whitespace()
                                    .next()
                                    .is_some_and(|v| v.eq_ignore_ascii_case("WHILE"))
                            {
                                depth -= 2;
                            }
                            let owner = &addr[..if depth == 0 { 0 } else { depth + 1 }];
                            // SPEC-05：只有稳定整数可作为已知下标，不可代入注入前的默认值。
                            let ty = if in_repeat(key) {
                                value.as_ref().map(|_| declared(kind(&value)))
                            } else if matches!(value, Some(Known(Value::Int(_))))
                                && (input || reach[pc] != Reach::Direct)
                            {
                                Some(DynamicInt)
                            } else {
                                value
                            };
                            symbols.insert((owner, key), ty);
                        }
                        continue;
                    }
                    // SPEC-05：短路两臂都产生 BOOL。顺序读编译结果时先丢掉条件与右值，
                    // 保留跳转目标处的布尔常量作为唯一结果，不把它当作 0 或 1。
                    Op::Branch { .. } | Op::Bool => {
                        stack.pop();
                        // SPEC-05：字面短路必跳过的右侧不能触发参数检查。保留目标处的 BOOL 压栈。
                        if let Op::Branch { target, .. } = ins.op
                            && matches!(self.code[target].op, Op::Push(Value::Bool(_)))
                            && self.literal_branch(pc) == Some(true)
                        {
                            skip_until = target;
                        }
                        continue;
                    }
                    Op::Unary(op) => {
                        let v = stack.pop().unwrap();
                        match op.as_str() {
                            "not" => Some(DynamicBool),
                            "+" | "-" if kind(&v) == "DOUBLE" => Some(DynamicDouble),
                            _ => {
                                integer(kind(&v))?;
                                if let Some(Known(n)) = v {
                                    Some(expr::unary(op, n).map_or(DynamicInt, Known))
                                } else {
                                    Some(DynamicInt)
                                }
                            }
                        }
                    }
                    Op::Binary(op) => {
                        let (b, a) = (stack.pop().unwrap(), stack.pop().unwrap());
                        binary(op, a, b).map_err(error)?
                    }
                    Op::Call(name, n) => {
                        let args = &stack[stack.len() - n..];
                        let ty = match name.to_ascii_uppercase().as_str() {
                            "WAIT" | "BEEP" | "RAND" => {
                                for arg in args {
                                    integer(kind(arg))?;
                                }
                                if name.eq_ignore_ascii_case("RAND") {
                                    Some(DynamicInt)
                                } else {
                                    Some(Known(Value::Void))
                                }
                            }
                            "LEN" if !matches!(kind(&args[0]), UNKNOWN | "STRING" | "ARRAY") => {
                                return Err(error("LEN 需要字符串或数组".into()));
                            }
                            // SPEC-05：长度只取已有元数据，不为预检复制或展开数组。
                            "LEN" => Some(match &args[0] {
                                Some(Array(Some(n), _) | Text(Some(n))) => {
                                    Known(Value::Int(*n as i32))
                                }
                                Some(Known(Value::Text(v))) => {
                                    Known(Value::Int(v.chars().count() as i32))
                                }
                                _ => DynamicInt,
                            }),
                            "TIME" => Some(DynamicInt),
                            "PRINT" | "ALERT" => Some(Known(Value::Void)),
                            "APPEND" => match (&args[0], &args[1]) {
                                (Some(a @ Array(Some(_), _)), Some(v)) => Some(
                                    a.clone()
                                        .append(v.clone(), false)
                                        .ok_or_else(|| error("APPEND 元素类型与数组不符".into()))?,
                                ),
                                _ if matches!(kind(&args[0]), "ARRAY" | UNKNOWN) => {
                                    Some(declared("ARRAY"))
                                }
                                _ => return Err(error("APPEND 需要数组".into())),
                            },
                            _ => {
                                let f = &self.functions[name];
                                let owner = self.code[f.entry].address.as_slice();
                                for ((param, expected), actual) in f.parameters.iter().zip(args) {
                                    check(expected, actual)?;
                                    // SPEC-30：只用唯一调用处实际传入的数组。多处调用不能相互污染。
                                    if expected.ends_with("[]") && calls[name] == 1 {
                                        symbols.insert(
                                            (owner, self.variable_key(owner, param.as_str())),
                                            actual.clone(),
                                        );
                                    }
                                }
                                Some(
                                    arrays
                                        .get(&f.entry)
                                        .cloned()
                                        .unwrap_or_else(|| declared(&f.returns)),
                                )
                            }
                        };
                        stack.truncate(stack.len() - n);
                        ty
                    }
                    Op::Array(n) => {
                        // SPEC-05：字面量本身必须同型，即使随后只取 LEN。异型拼接走加法。
                        let mut known = stack[stack.len() - n..]
                            .iter()
                            .map(kind)
                            .filter(|v| *v != UNKNOWN);
                        if let Some(first) = known.next()
                            && known.any(|v| v != first)
                        {
                            return Err(error("数组元素类型必须一致".into()));
                        }
                        let items: Option<Vec<_>> = stack.drain(stack.len() - n..).collect();
                        Some(items.map_or_else(
                            || declared("ARRAY"),
                            |v| Array(Some(*n), Rc::new(Elements::Items(v))),
                        ))
                    }
                    Op::Index | Op::Slice => {
                        let bound = |v: Operand| {
                            // SPEC-05：只有切片可省略边界，普通下标不能用 WAIT 等 VOID 结果。
                            if matches!(ins.op, Op::Index) || kind(&v) != "VOID" {
                                integer(kind(&v))?;
                            }
                            Ok::<_, ScriptError>(v.unwrap_or(DynamicInt))
                        };
                        let end = if matches!(ins.op, Op::Slice) {
                            Some(bound(stack.pop().unwrap())?)
                        } else {
                            None
                        };
                        let start = bound(stack.pop().unwrap())?;
                        let target = stack.pop().unwrap();
                        if !matches!(kind(&target), "STRING" | "ARRAY" | UNKNOWN) {
                            return Err(error("索引或切片需要字符串或数组".into()));
                        }
                        if let Some(end) = end {
                            target.map(|v| {
                                if v.text() {
                                    return Text(None);
                                }
                                if !matches!(start, DynamicInt)
                                    && !matches!(end, DynamicInt)
                                    && let Some(slice) = v.clone().slice(start, end)
                                {
                                    return slice;
                                }
                                // SPEC-05：无法确定的切片只保留共同元素类型，不能沿用首项。
                                Array(None, Rc::new(Elements::Dynamic(common_element(&v))))
                            })
                        } else if let Known(Value::Int(i)) = start {
                            target.and_then(|v| {
                                usize::try_from(i)
                                    .ok()
                                    .and_then(|n| v.element(n))
                                    .or_else(|| common_element(&v))
                            })
                        } else {
                            target.as_ref().and_then(common_element)
                        }
                    }
                    Op::Return if body => {
                        check(returns[&addr[..2]].0, &stack.pop().unwrap())?;
                        continue;
                    }
                    Op::LoopInit(counter) => {
                        for operand in &stack {
                            integer(kind(operand))?;
                        }
                        if let Some(name) = counter {
                            counters.insert((addr, self.variable_key(addr, name.as_str())));
                            symbols.insert(
                                (addr, self.variable_key(addr, name.as_str())),
                                Some(DynamicInt),
                            );
                        }
                        continue;
                    }
                    Op::Stick { polar, timed, .. } => {
                        // SPEC-30：录制坐标为整数；手写极角仍支持小数，不能套用时长规则。
                        if *timed {
                            integer(kind(&stack.pop().unwrap()))?;
                        }
                        for v in stack.iter().map(kind) {
                            if !*polar || v != "DOUBLE" {
                                integer(v)?;
                            }
                        }
                        continue;
                    }
                    Op::Wait | Op::Button { timed: true, .. } => {
                        integer(kind(&stack.pop().unwrap()))?;
                        continue;
                    }
                    _ => continue,
                };
                stack.push(result);
            }
        }
        Ok(())
    }
}
