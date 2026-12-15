//! SPEC-05/09：自动任务在测种前冻结脚本。这里只检查编译时已有的类型，
//! 不执行指令、读取设备或按玩家的循环次数展开，编辑器仍可保存和检查未完成的脚本。

use super::{Elements, Initial, Op, ScriptError, ScriptProgram, Value, child, expr, head};
use Initial::{Array, DynamicBool, DynamicDouble, DynamicInt, Known, Text};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

// SPEC-05：None 表示此处没有静态类型证据。与入口声明复用 Initial 的数组、拼接和切片，
// 只保留字面下标需要的常量，不展开循环、不执行调用或据此判断运行必然成功。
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
            return Ok(a.unwrap().binary(op, b.unwrap(), false));
        }
        "+" if left == "STRING" && right == left => Text(None),
        _ if left == "INT" && right == left => DynamicInt,
        "+" | "-" | "*" | "/" if numeric => DynamicDouble,
        _ => return Err(format!("运算符 {op} 不支持 {left} 和 {right}")),
    }))
}

impl ScriptProgram {
    // SPEC-30：数组签名只保证值是数组，解释器不转换实际元素。直接返回常量表时
    // 可在调用处取到元素类型。依赖实参、外部读数或分支的返回值不从签名猜测。
    fn returned_array(&self, entry: usize) -> Operand {
        let line = self.code.get(entry + 1)?;
        let (op, text) = head(self.signatures.get(&line.address)?);
        if op != "RETURN"
            || self.code[entry + 1..]
                .iter()
                .take_while(|i| i.address == line.address)
                .any(|i| matches!(i.op, Op::Read(_) | Op::Call(..)))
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

    // SPEC-05：只有字面 IF 的确定首分支能直接更新外层的数组类型，其余写入可能被跳过。
    fn direct_assignment(&self, addr: &[usize]) -> bool {
        (2..addr.len()).step_by(2).all(|depth| {
            let owner = &addr[..depth];
            if addr[depth] != 1 || head(&self.signatures[owner]).0 != "IF" {
                return false;
            }
            let test = &self.signatures[&child(owner, 0)];
            matches!(expr::parse(test), Ok(expr::Expr::Value(v)) if v.truth())
        })
    }

    /// 按原版检查自动脚本中可确定的循环次数、上下界、步长及动作毫秒数等类型。
    /// `inputs` 是按实际模式另行校验的入口参数名。只读，不代入具体值，冲突返回源文件与行号。
    pub fn validate_automation_types(&self, inputs: &[&str]) -> Result<(), ScriptError> {
        // SPEC-30：地址前缀区分函数、分支和计数器。入口和库按定义处区分单 $，
        // 与解释器相同，形参与计数器只在正文里遮蔽同名外层变量。
        let mut symbols = BTreeMap::new();
        let mut calls = BTreeMap::new();
        let mut written = BTreeSet::new();
        for ins in &self.code {
            match &ins.op {
                Op::Call(name, _) => *calls.entry(name).or_insert(0usize) += 1,
                Op::Set(name) if self.in_function(&ins.address) => {
                    written.insert(self.variable_key(&ins.address, name.as_str()));
                }
                _ => {}
            }
        }
        let mut returns = BTreeMap::new();
        let mut arrays = BTreeMap::new();
        for f in self.functions.values() {
            // SPEC-30：同一函数可能被大量调用，常量表只解析一次并共享，不能反复展开。
            if f.returns.ends_with("[]")
                && f.external_module.is_none()
                && let Some(array) = self.returned_array(f.entry)
            {
                arrays.insert(f.entry, array);
            }
            let owner = self.code[f.entry].address.as_slice();
            returns.insert(owner, f.returns.as_str());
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
            for ins in &self.code {
                let addr = ins.address.as_slice();
                if self.in_function(addr) != body {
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
                let check = |expected: &str, actual: &str| match expected {
                    "INT" => integer(actual),
                    "STRING" | "VOID" => Ok(()),
                    "PTR" if actual == "INT" => Ok(()),
                    _ if actual == UNKNOWN
                        || expected == actual
                        || expected.ends_with("[]") && actual == "ARRAY" =>
                    {
                        Ok(())
                    }
                    _ => Err(error(format!("需要 {expected} 类型，实际为 {actual}"))),
                };
                let binding = |key| {
                    (0..addr.len()).rev().find_map(|i| {
                        let owner = &addr[..i];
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
                        // SPEC-30：函数可能重写根数组。调用帧本地新建的表不受其他函数同名赋值影响。
                        binding(key).and_then(|(owner, v)| {
                            if owner.is_empty() && kind(&v) == "ARRAY" && written.contains(&key) {
                                Some(declared("ARRAY"))
                            } else {
                                v
                            }
                        })
                    }
                    Op::Set(name) => {
                        let value = stack.pop().unwrap();
                        let key = self.variable_key(addr, name.as_str());
                        if let Some((owner, previous)) = binding(key) {
                            let (before, after) = (kind(&previous), kind(&value));
                            // SPEC-05：整表重写可改变元素类型，不能沿用之前的下标结论。
                            if before == "ARRAY" && matches!(after, "ARRAY" | UNKNOWN) {
                                symbols.insert(
                                    (owner, key),
                                    if self.direct_assignment(addr) {
                                        value
                                    } else {
                                        Some(declared("ARRAY"))
                                    },
                                );
                            } else if before != after
                                && before != UNKNOWN
                                && after != UNKNOWN
                                && (key.0 || !inputs.contains(&name.as_str()))
                            {
                                // SPEC-09：入口开关由对应模式校验。未启用的开关不能阻止其他模式启动。
                                return Err(error(format!(
                                    "不能把 {after} 赋给 {before} 变量 {name}"
                                )));
                            }
                        } else {
                            // SPEC-30：WHILE 与外层共享作用域，只有 IF 分支、FOR 和函数会新建局部作用域。
                            let mut depth = addr.len() - 2;
                            while depth != 0
                                && self.signatures[&addr[..depth]]
                                    .split_whitespace()
                                    .next()
                                    .is_some_and(|v| v.eq_ignore_ascii_case("WHILE"))
                            {
                                depth -= 2;
                            }
                            let owner = &addr[..if depth == 0 { 0 } else { depth + 1 }];
                            // 变量的整数值在循环或注入后可能改变，只用其类型，避免把默认值当作下标。
                            let ty = if matches!(value, Some(Known(Value::Int(_)))) {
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
                        continue;
                    }
                    Op::Unary(op) => {
                        let v = stack.pop().unwrap();
                        match op.as_str() {
                            "not" => Some(DynamicBool),
                            "+" | "-" if kind(&v) == "DOUBLE" => Some(DynamicDouble),
                            _ => {
                                integer(kind(&v))?;
                                Some(DynamicInt)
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
                            "TIME" | "LEN" => Some(DynamicInt),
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
                                    check(expected, kind(actual))?;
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
                            if kind(&v) != "VOID" {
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
                            target.and_then(|v| v.slice(start, end))
                        } else if let Known(Value::Int(i)) = start {
                            target.and_then(|v| v.element(usize::try_from(i).ok()?))
                        } else {
                            // SPEC-05：动态下标只用同型字面量的元素类别，异型拼接不能猜测首元素。
                            match &target {
                                Some(Text(_) | Known(Value::Text(_))) => Some(Text(None)),
                                Some(Array(_, items))
                                    if let Elements::Items(values) = items.as_ref() =>
                                {
                                    values.first().map(|v| declared(kind(&Some(v.clone()))))
                                }
                                _ => None,
                            }
                        }
                    }
                    Op::Return if body => {
                        check(returns[&addr[..2]], kind(&stack.pop().unwrap()))?;
                        continue;
                    }
                    Op::LoopInit(counter) => {
                        for operand in &stack {
                            integer(kind(operand))?;
                        }
                        if let Some(name) = counter {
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
