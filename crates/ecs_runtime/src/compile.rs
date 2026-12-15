mod automation_types;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

use ecs_assets::{ScriptBundle, ScriptLocation, import_path, strip_comment};

use crate::{
    StickSide,
    expr::{self, Expr, Value},
    runtime::{append_value, declared, index_value, length_value, slice_value},
};

/// 编译、运行、适配器或热改错误。`location` 的行号从 1 起算，`code` 可用于分类。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptError {
    pub code: String,
    pub message: String,
    pub location: ScriptLocation,
}

impl ScriptError {
    pub(crate) fn new(code: &str, message: impl Into<String>, location: &ScriptLocation) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            location: location.clone(),
        }
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: {}",
            self.location.file, self.location.line, self.message
        )
    }
}
impl std::error::Error for ScriptError {}

pub(crate) type Address = Vec<usize>;

#[derive(Clone, Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) enum Op {
    Mark,
    Push(Value),
    Read(String),
    Set(String),
    Unary(String),
    Binary(String),
    Bool,
    Branch {
        truth: bool,
        target: usize,
    },
    Jump(usize),
    Call(String, usize),
    Array(usize),
    Concat(usize),
    Index,
    Slice,
    Pop,
    Wait,
    Button {
        key: String,
        pressed: bool,
        timed: bool,
    },
    Stick {
        side: StickSide,
        polar: bool,
        timed: bool,
    },
    Output {
        alert: bool,
    },
    LoopInit(Option<String>),
    LoopTest {
        owner: Address,
        target: usize,
    },
    LoopNext(Address),
    LoopDrop(Address),
    Return,
    Halt,
}

#[derive(Clone, Debug)]
pub(crate) struct Instruction {
    pub op: Op,
    pub address: Address,
    pub phase: usize,
    pub location: ScriptLocation,
}

#[derive(Clone, Debug)]
pub(crate) struct Function {
    pub entry: usize,
    pub parameters: Vec<(String, String)>,
    pub returns: String,
    pub external_module: Option<String>,
}

/// 编译时的单条赋值。位置是源文件中从 1 起算的物理行，右值保留去掉注释和首尾空白后的原文。
#[derive(Clone, Copy, Debug)]
pub struct ScriptAssignment<'a> {
    pub name: &'a str,
    pub operator: &'a str,
    pub rhs: &'a str,
    pub in_entry: bool,
    pub top_level: bool,
    pub location: &'a ScriptLocation,
}

impl ScriptAssignment<'_> {
    /// 读取直接赋值的固定十进制整数，单位由变量决定。复合赋值、表达式或超出 i32 范围返回 `None`。
    pub fn fixed_integer(&self) -> Option<i32> {
        // SPEC-05/09/31：ECS 允许单个符号后有空白。按原文检查范围，避免通用表达式的
        // 无符号转有符号回绕把越界默认值变成合法值，同时允许 -2147483648。
        let digits = self
            .rhs
            .strip_prefix(['+', '-'])
            .unwrap_or(self.rhs)
            .trim_start();
        if self.operator != "=" || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let magnitude = digits.parse::<i64>().ok()?;
        let value = if self.rhs.starts_with('-') {
            -magnitude
        } else {
            magnitude
        };
        i32::try_from(value).ok()
    }
}

/// 已编译的脚本 AST 所生成的可执行程序。可在多个运行之间克隆和复用。
/// 编译阶段只处理字符串及包内路径，视觉标签的实际求值由运行时负责。
#[derive(Clone, Debug)]
pub struct ScriptProgram {
    pub(crate) code: Vec<Instruction>,
    pub(crate) signatures: BTreeMap<Address, String>,
    pub(crate) positions: BTreeMap<(Address, usize), usize>,
    pub(crate) functions: BTreeMap<String, Function>,
    pub(crate) units: Vec<String>,
    pub(crate) labels: BTreeSet<String>,
    // SPEC-30：有 IMPORT 时才记录两边各自声明的单 $ 根变量，函数可在其声明前定义。
    pub(crate) import_globals: BTreeSet<(bool, String)>,
}

impl ScriptProgram {
    // SPEC-30：所有导入库共用一个单 $ 作用域，入口是最后一个单元。_ 和 $$ 沿用共享规则。
    // 用定义处的地址区分，调用、续跑或热改后也不能按调用方所在文件选取变量。
    pub(crate) fn variable_key<S: AsRef<str>>(&self, address: &[usize], name: S) -> (bool, S) {
        (
            address[0] + 1 != self.units.len() && single_dollar(name.as_ref()),
            name,
        )
    }

    /// 静态出现过的标签名，供自动任务预检使用。手动运行可能不会执行到这些标签。
    pub fn label_references(&self) -> &BTreeSet<String> {
        &self.labels
    }

    /// 按编译顺序只读枚举导入库和入口中完整匹配 `name` 的赋值。无匹配时迭代器为空。
    /// 每个物理写入位置只列一次，包括未调用函数和未执行分支。执行副本替换后仍返回源声明。
    pub fn assignments<'a>(&'a self, name: &'a str) -> impl Iterator<Item = ScriptAssignment<'a>> {
        (0..self.code.len()).filter_map(move |pc| self.assignment_at(pc, name))
    }

    fn assignment_at(&self, pc: usize, name: &str) -> Option<ScriptAssignment<'_>> {
        let ins = &self.code[pc];
        if !matches!(&ins.op, Op::Set(key) if key == name) {
            return None;
        }
        // SPEC-05/09：只有实际赋值才产生 Set。入口是最后一个文件单元，最外层地址只含
        // 文件和语句序号，缩进、函数形参、FOR 计数器及条件真值都不能改变声明层级。
        let (name, operator, rhs) = assignment(&self.signatures[&ins.address])?;
        Some(ScriptAssignment {
            name,
            operator,
            rhs,
            in_entry: ins.address[0] + 1 == self.units.len(),
            top_level: ins.address.len() == 2,
            location: &ins.location,
        })
    }

    /// 将本次执行副本入口文件中同名 `_` 参数或单 `$` 变量的全部直接赋值右值换成整数，单位沿用脚本变量。
    /// 保留原位置和导入库，不改其它赋值。名称不符或入口没有该声明时不修改程序。
    pub fn replace_entry_integer(&mut self, name: &str, value: i32) {
        if !name.starts_with('_') && !single_dollar(name) {
            return;
        }
        for pc in 0..self.code.len() {
            if !self
                .assignment_at(pc, name)
                .is_some_and(|write| write.in_entry && write.operator == "=")
            {
                continue;
            }
            // SPEC-05/09/31：入口全文替换须覆盖函数和分支，执行原右值中的调用可能多发按键。
            // 赋值的前序指令只计算右值；保留指令数，避免移动跳转、调用和报错位置。
            let start = pc - self.code[pc].phase;
            self.code[start].op = Op::Push(Value::Int(value));
            for old in &mut self.code[start + 1..pc] {
                old.op = Op::Mark;
            }
        }
    }

    /// 将入口文件中单 `$` 开关各次直接赋值开头的十进制整数换为 `value`。
    /// 支持 Rust 的显式正号，`signed` 指原脚本是否匹配负号。名称无效、引用、复合赋值与导入库保持原样。
    pub fn replace_entry_local_digits(&mut self, name: &str, value: i32, signed: bool) {
        if !single_dollar(name) {
            return;
        }
        for pc in 0..self.code.len() {
            let ins = &self.code[pc];
            if ins.address[0] + 1 != self.units.len()
                || !matches!(&ins.op, Op::Set(key) if key == name)
            {
                continue;
            }
            let Some((_, "=", rhs)) = assignment(&self.signatures[&ins.address]) else {
                continue;
            };
            // SPEC-05/09：原版只替换赋值开头的数字。保留右侧其它计算、非数字赋值及调用帧作用域，
            // 直接改副本中的常量，避免替换到注释、字符串或同名的导入库变量。
            // SPEC-05/09：Rust 接受 +1、+ 01 等十进制初值，出洞或切队首后也要改写。
            // 一元正号不改变数值，仍只替换第一个数字，保留其余运算和原版负号规则。
            let rhs = rhs.strip_prefix('+').map_or(rhs, str::trim_start);
            let negative = signed && rhs.starts_with('-');
            let digits = if negative { &rhs[1..] } else { rhs };
            let start = pc - ins.phase;
            if digits.as_bytes().first().is_some_and(u8::is_ascii_digit)
                && !digits.starts_with("0x")
                && !digits.starts_with("0X")
                && let Op::Push(Value::Int(number)) = &mut self.code[start].op
            {
                *number = if negative {
                    value.wrapping_neg()
                } else {
                    value
                };
            }
        }
    }

    // SPEC-05/30：入口和库的函数体都有自己的调用栈，不是主流程声明。
    pub(crate) fn in_function(&self, address: &[usize]) -> bool {
        address.len() > 2
            && self.signatures[&address[..2]]
                .split_whitespace()
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case("FUNC"))
    }

    // SPEC-05/09：只沿编译器已经确定的短路跳转跳过调用。没有字面值就不能假定调用发生。
    fn literal_branch(&self, pc: usize) -> Option<bool> {
        let Op::Branch { truth, .. } = self.code[pc].op else {
            return None;
        };
        match &self.code[pc.checked_sub(1)?].op {
            Op::Push(v) => Some(v.truth() == truth),
            _ => None,
        }
    }

    // SPEC-05/09：只核对通向本次调用的短路条件。左子树会先求值，外层右值不能撤回写入。
    // IF 的首个条件必经，ELIF 可能已被前面的分支跳过，不能假定其中的调用会执行。
    fn expression_calls(&self, pc: usize, vars: &BTreeMap<(bool, &str), Initial>) -> Option<bool> {
        let ins = &self.code[pc];
        let condition = ins.address.len() % 2 == 1;
        if condition && ins.address.last() != Some(&0) {
            return None;
        }
        let prefix = &self.code[pc - ins.phase..pc];
        if !prefix.iter().any(|i| matches!(i.op, Op::Branch { .. })) {
            return Some(true);
        }
        if prefix
            .iter()
            .chain(
                self.code[pc + 1..]
                    .iter()
                    .take_while(|i| i.address == ins.address),
            )
            .any(|i| matches!(i.op, Op::Call(..)))
        {
            return None;
        }
        // SPEC-05：同一表达式只有一次调用。沿原有语法树回溯，只在调用位于右侧时
        // 记录左值应有的真假，再从外向内检查；已短路的内层不读取设备或变量。
        fn call_guards(node: Expr, guards: &mut Vec<(Expr, bool)>) -> bool {
            match node {
                Expr::Call(..) => true,
                Expr::Binary(op, left, right) if matches!(op.as_str(), "and" | "or") => {
                    if call_guards(*right, guards) {
                        guards.push((*left, op == "and"));
                        true
                    } else {
                        call_guards(*left, guards)
                    }
                }
                // SPEC-05/09：NOT、比较、数组和下标都先求操作数，不会撤回内部已执行的调用。
                Expr::Unary(_, value) => call_guards(*value, guards),
                Expr::Binary(_, left, right) | Expr::Index(left, right) => {
                    call_guards(*left, guards) || call_guards(*right, guards)
                }
                Expr::Array(items) => items.into_iter().any(|item| call_guards(item, guards)),
                Expr::Slice(value, start, end) => {
                    call_guards(*value, guards)
                        || start.is_some_and(|v| call_guards(*v, guards))
                        || end.is_some_and(|v| call_guards(*v, guards))
                }
                Expr::Value(_) | Expr::Read(_) => false,
            }
        }
        let text = self.signatures.get(&ins.address)?;
        let rhs = if condition {
            text.as_str()
        } else {
            let (_, "=", rhs) = assignment(text)? else {
                return None;
            };
            rhs
        };
        let mut guards = Vec::new();
        if !call_guards(expr::parse(rhs).ok()?, &mut guards) {
            return None;
        }
        for (left, required) in guards.into_iter().rev() {
            if self
                .initial_value(left, vars, false, &ins.address, None)?
                .truth()?
                != required
            {
                return Some(false);
            }
        }
        Some(true)
    }

    // SPEC-05/09：WHILE 的回边在条件前，退出那次也会调用函数。FOR 的计数表达式在回边外。
    fn while_test(&self, site: &Instruction) -> Option<&str> {
        let (kind, test) = head(self.signatures.get(&site.address)?);
        (site.address.len().is_multiple_of(2) && kind == "WHILE").then_some(test)
    }

    // SPEC-05/09：只对每次等量增减同一整数并立即返回它的条件求末值，不实际调用函数。
    // 循环体内若有相关写入或可能提前跳出，末值不能用于证明本轮或循环后的声明必达。
    fn while_exit_value(
        &self,
        pc: usize,
        test: &str,
        write: &Instruction,
        first: &Initial,
        relevant: &BTreeSet<usize>,
        vars: &BTreeMap<(bool, &str), Initial>,
    ) -> Option<Initial> {
        let owner = &self.code[pc].address;
        let mut may_continue = false;
        let mut once = false;
        for (site, ins) in self
            .code
            .iter()
            .enumerate()
            .skip(pc + 1)
            .take_while(|(_, i)| i.address.starts_with(owner))
        {
            if ins.address == *owner {
                continue;
            }
            if relevant.contains(&site) {
                return None;
            }
            if matches!(ins.op, Op::Jump(_)) {
                match head(&self.signatures[&ins.address]).0.as_str() {
                    // SPEC-05：直接 BREAK 与条件首次为假均只求值一次，CONTINUE 则会回到条件。
                    "BREAK" if !may_continue && ins.address.len() == owner.len() + 2 => {
                        once = true;
                        break;
                    }
                    "BREAK" => return None,
                    "CONTINUE" => may_continue = true,
                    _ => {}
                }
            }
        }
        let mut condition = expr::parse(test).ok()?;
        // SPEC-05：必经的独立整数常量不会累加。首次后直接退出也只写一次，但条件本身须类型相容。
        let statement = &self.signatures[&write.address];
        if once
            || assignment(statement)
                .is_some_and(|(_, op, rhs)| op == "=" && rhs.parse::<i32>().is_ok())
        {
            self.initial_value(condition, vars, false, owner, None)?;
            return Some(first.clone());
        }
        let Op::Call(name, 0) = &self.code[pc].op else {
            return None;
        };
        let function = self.functions.get(name)?;
        let Op::Set(key) = &write.op else { return None };
        let start = function.entry + 1;
        let set = start + write.phase;
        if function.returns != "INT"
            || self.code.get(start)?.address != write.address
            || !matches!(&self.code.get(set + 1)?.op, Op::Read(k) if k == key)
            || !matches!(&self.code.get(set + 2)?.op, Op::Return)
        {
            return None;
        }
        let Initial::Known(Value::Int(first)) = first else {
            return None;
        };
        let step = loop_increment(statement)?;
        let start = i64::from(*first) - step;
        i32::try_from(start).ok()?;
        // SPEC-05：只越过不改变真假与求值次数的外层运算，不能忽略另一侧的调用或设备读数。
        let mut negated = false;
        let (op, left, right) = loop {
            match condition {
                Expr::Unary(op, value) if op == "not" => {
                    negated = !negated;
                    condition = *value;
                }
                Expr::Binary(op, left, right) if matches!(op.as_str(), "and" | "or") => {
                    let Expr::Value(v) = *right else { return None };
                    if v.truth() != (op == "and") {
                        return None;
                    }
                    condition = *left;
                }
                Expr::Binary(op, left, right) if matches!(op.as_str(), "<" | "<=" | ">" | ">=") => {
                    break (op, *left, *right);
                }
                _ => return None,
            }
        };
        // SPEC-05：包装(检查()) 的比较值来自外层，不能用内层的自增推算退出时刻。
        let (reverse, bound) = match (left, right) {
            (Expr::Call(f, args), n) if &f == name && args.is_empty() => {
                (false, integer_literal(n)?)
            }
            (n, Expr::Call(f, args)) if &f == name && args.is_empty() => {
                (true, integer_literal(n)?)
            }
            _ => return None,
        };
        let increasing = op.starts_with('<') ^ reverse ^ negated;
        let direction = if increasing { 1 } else { -1 };
        let distance = (bound - start) * direction + i64::from(op.ends_with('=') ^ negated);
        if step * direction >= distance {
            return Some(Initial::Known(Value::Int(*first)));
        }
        if step.signum() != direction {
            return None;
        }
        // SPEC-05：含等条件需再跨过一个整数。以 i64 算首次为假的位置，发生 i32 回绕就放弃推算。
        let calls = (distance + step.abs() - 1) / step.abs();
        let last = i32::try_from(start + calls * step).ok()?;
        Some(Initial::Known(Value::Int(last)))
    }

    // SPEC-05/09/30：函数可改写 $$ 和定义方已有的根变量。只从调用点追踪相关写入，
    // 不执行函数、不读设备。沿用真实跳转目的地，只保留必经的常量，递归或条件写入视作未知。
    fn called_writes<'a>(
        &'a self,
        name: &'a str,
        needed: &BTreeSet<(bool, &str)>,
    ) -> Vec<(&'a Instruction, bool)> {
        let mut result = Vec::new();
        let mut pending = vec![(name, true)];
        let mut seen = BTreeSet::new();
        let mut repeated = false;
        while let Some((callee, mut direct)) = pending.pop() {
            let Some(function) = self.functions.get(callee) else {
                continue;
            };
            if !seen.insert(callee) {
                repeated = true;
                continue;
            }
            let owner = &self.code[function.entry].address;
            let mut skip = 0;
            for (pc, ins) in self
                .code
                .iter()
                .enumerate()
                .skip(function.entry)
                .take_while(|(_, i)| i.address.starts_with(owner))
            {
                if pc < skip {
                    continue;
                }
                match &ins.op {
                    Op::Branch { target, .. } if direct => match self.literal_branch(pc) {
                        Some(true) => skip = *target,
                        Some(false) => {}
                        None => direct = false,
                    },
                    Op::Jump(to) if direct && *to > pc => skip = *to,
                    Op::LoopTest { .. } | Op::Jump(_) => direct = false,
                    Op::Return if direct => break,
                    Op::Call(other, _) if self.functions.contains_key(other) => {
                        // SPEC-05：外层函数内的 WHILE 同样会重访条件，不能把间接写入当成单次。
                        pending.push((other.as_str(), direct && self.while_test(ins).is_none()))
                    }
                    Op::Set(key)
                        if needed.contains(&self.variable_key(&ins.address, key.as_str())) =>
                    {
                        if single_dollar(key) && function.parameters.iter().any(|(p, _)| p == key) {
                            continue;
                        }
                        let constant = direct
                            && !self.code[pc - ins.phase..pc].iter().any(|i| {
                                matches!(&i.op, Op::Read(k) if k != key)
                                    || matches!(i.op, Op::Call(..))
                            });
                        result.push((ins, constant));
                    }
                    _ => {}
                }
            }
        }
        // 间接调用被去重后不能推断跨函数的写入次序，更不能将递归看成只执行一次。
        if repeated || (seen.len() > 1 && result.len() > 1) {
            for (_, constant) in &mut result {
                *constant = false;
            }
        }
        result
    }

    // SPEC-05：找出循环内会变的变量。只有必经的常量调用独占所有跨轮依赖，且没有计数器、
    // 提前跳转或只读写入，才能用第二轮代表余下各轮。其它情况沿用未知值，不能将首轮当作末轮。
    fn loop_dependencies<'a>(
        &'a self,
        owner: &[usize],
        name: &str,
        needed: &BTreeSet<(bool, &str)>,
        relevant: &BTreeSet<usize>,
    ) -> Option<(BTreeSet<(bool, &'a str)>, bool)> {
        let mut writes = BTreeSet::new();
        let mut reset = BTreeSet::new();
        let mut reads = BTreeSet::new();
        let mut stable =
            owner.len() == 2 && loop_counter(head(&self.signatures[owner]).1).is_none();
        let start = self.positions[&(owner.to_vec(), 0)];
        for (site, item) in self
            .code
            .iter()
            .enumerate()
            .skip(start)
            .take_while(|(_, i)| i.address.starts_with(owner))
        {
            if item.address.len() <= owner.len() {
                continue;
            }
            match &item.op {
                Op::Read(key) => {
                    reads.insert(self.variable_key(&item.address, key.as_str()));
                }
                Op::Set(key) => {
                    let binding = self.variable_key(&item.address, key.as_str());
                    stable &= !key.starts_with('_') && key != name && !reset.contains(&binding);
                    writes.insert(binding);
                }
                // SPEC-05：只把必经的独立常量写入视作稳定；条件调用、复合赋值和提前跳转须保留未知值。
                Op::Call(f, _) => {
                    for (write, constant) in self.called_writes(f, needed) {
                        let (key, op, rhs) = assignment(&self.signatures[&write.address])?;
                        let binding = self.variable_key(&write.address, key);
                        stable &= relevant.contains(&site)
                            && constant
                            && item.address.len() == owner.len() + 2
                            && item.phase == 0
                            && op == "="
                            && rhs.parse::<i32>().is_ok()
                            && key.starts_with("$$")
                            && !writes.contains(&binding);
                        reset.insert(binding);
                        writes.insert(binding);
                    }
                }
                Op::LoopInit(_) | Op::Jump(_) if item.address.len() % 2 == 0 => stable = false,
                _ => {}
            }
        }
        stable &= !reset.is_empty() && reads.intersection(&writes).all(|key| reset.contains(key));
        Some((writes, stable))
    }

    /// 查询入口主流程中能接收整数覆盖的 `_` 参数或单 `$` 局部初值，返回去注释后的原始表达式。
    /// 不执行脚本或读设备。缺声明、无法确认声明必达、只读参数重复写入或初值类型不符均返回 `None`。
    pub fn integer_initializer(&self, name: &str) -> Option<&str> {
        self.integer_initializer_with_inputs(name, &[])
    }

    /// 按任务实际可能改写的其他入口整数名 `inputs` 复核声明。返回原始右值，不修改程序。
    /// 若只有某个默认值才能到达该声明，运行副本不能保证注入，返回 `None`。
    pub fn integer_initializer_with_inputs(&self, name: &str, inputs: &[&str]) -> Option<&str> {
        if !name.starts_with(['_', '$']) || name.starts_with("$$") {
            return None;
        }
        // SPEC-05/09：从编译后的赋值反查初值依赖，只检查相关声明，不探跑按键、循环或函数体。
        let mut needed = BTreeSet::from([(false, name)]);
        let mut guards = BTreeSet::new();
        let mut assignments = Vec::new();
        let mut calls = BTreeMap::new();
        for (pc, ins) in self.code.iter().enumerate().rev() {
            // SPEC-05/09：沿循环回边补齐条件和赋值右侧的传递依赖。比如第二轮才执行 h=g，
            // 必须先知道首轮末尾改写的 g 也有关，不能用循环前的值误放缺失或重复的声明。
            if let Op::Jump(start) = ins.op
                && start < pc
                && !self.in_function(&ins.address)
            {
                let body = &self.code[start..pc];
                loop {
                    let before = needed.len();
                    // SPEC-05：CONTINUE 也可能受上轮末值控制。只追踪能跳过相关写入的跳转。
                    let mut next_write = pc;
                    for (offset, item) in body.iter().enumerate().rev() {
                        let related = match &item.op {
                            Op::Set(key)
                                if needed
                                    .contains(&self.variable_key(&item.address, key.as_str())) =>
                            {
                                next_write = start + offset;
                                true
                            }
                            Op::Jump(to) => next_write < *to && next_write < pc,
                            _ => false,
                        };
                        if related {
                            for depth in (ins.address.len() + 2..=item.address.len()).step_by(2) {
                                guards.insert(&item.address[..depth]);
                            }
                        }
                    }
                    for item in body {
                        if let Op::Read(key) = &item.op
                            && guards.contains(&item.address[..item.address.len() / 2 * 2])
                        {
                            needed.insert(self.variable_key(&item.address, key.as_str()));
                        }
                    }
                    if before == needed.len() {
                        break;
                    }
                }
            }
            // SPEC-05：影响初值的条件也可能读取前面的变量。IF 的条件比语句地址多一级，
            // WHILE / FOR 直接使用语句地址。只追踪包围相关赋值的条件，忽略后续无关动作。
            if let Op::Read(key) = &ins.op {
                let owner = &ins.address[..ins.address.len() / 2 * 2];
                if guards.contains(owner) {
                    needed.insert(self.variable_key(&ins.address, key.as_str()));
                }
            }
            if !matches!(ins.op, Op::Set(_) | Op::Call(..) | Op::Jump(_))
                || self.in_function(&ins.address)
            {
                continue;
            }
            match &ins.op {
                Op::Set(key) if needed.contains(&self.variable_key(&ins.address, key.as_str())) => {
                }
                Op::Call(callee, _) if self.functions.contains_key(callee) => {
                    // SPEC-05/09/31：运行前已替换的右值、被短路的调用不会改变声明条件。
                    if (ins.address.len() % 2 == 0
                        && ins.address[0] + 1 == self.units.len()
                        && assignment(&self.signatures[&ins.address]).is_some_and(|(k, op, _)| {
                            op == "=" && k.starts_with('_') && (k == name || inputs.contains(&k))
                        }))
                        || (pc - ins.phase..pc).any(|i| {
                            matches!(self.code[i].op, Op::Branch { target, .. } if target > pc)
                                && self.literal_branch(i) == Some(true)
                        })
                    {
                        continue;
                    }
                    let writes = self.called_writes(callee, &needed);
                    if writes.is_empty() {
                        continue;
                    }
                    calls.insert(pc, writes);
                }
                // SPEC-05：只追踪能跳过相关赋值的 BREAK / CONTINUE。跳转目的地沿用编译器的
                // 多层循环地址，不把表达式短路或 IF 自己的跳转当作提前结束。
                Op::Jump(to)
                    if *to > pc
                        && assignments.last().is_some_and(|(next, _, _)| next < to)
                        && self.signatures.get(&ins.address).is_some_and(|s| {
                            matches!(head(s).0.as_str(), "BREAK" | "CONTINUE")
                        }) => {}
                _ => continue,
            }
            for depth in (2..ins.address.len() / 2 * 2).step_by(2) {
                guards.insert(&ins.address[..depth]);
            }
            let reads = self
                .code
                .get(pc.checked_sub(ins.phase)?..pc)?
                .iter()
                .filter_map(|input| match &input.op {
                    Op::Read(key) => Some(self.variable_key(&input.address, key.as_str())),
                    _ => None,
                });
            needed.extend(reads.clone());
            assignments.push((pc, ins, reads));
        }
        // SPEC-05：循环计数和日志变量不消耗参数写入次数。只保留反查到的声明及其依赖，
        // 跳转仍按实际顺序单独处理，声明后的 BREAK 也能阻止下一轮再次写入。
        let relevant = assignments.iter().map(|(pc, _, _)| *pc).collect();
        let mut vars: BTreeMap<_, Initial> = BTreeMap::new();
        let mut choices = BTreeMap::new();
        let mut loop_writes = BTreeMap::new();
        let mut earlier_reads = BTreeMap::<&[usize], BTreeSet<_>>::new();
        let mut counters: Vec<(&[usize], _, _)> = Vec::new();
        let mut initializer = None;
        let (mut skip_until, mut uncertain_until) = (0, 0);
        let mut left = assignments.len();
        let mut repeat: Option<(&[usize], usize, std::vec::IntoIter<LoopPass>)> = None;
        'assignment: while left > 0 || repeat.is_some() {
            // SPEC-05：只在控制条件或条件变量可能变化的轮次重新选择 IF。上一轮的 CONTINUE
            // 只能跳至本轮末尾，不得越过下一轮。计数器出循环时仍由外层绑定恢复。
            if let Some((owner, first, passes)) = repeat.as_mut()
                && (left == 0 || !assignments[left - 1].1.address.starts_with(owner))
            {
                if let Some(pass) = passes.next() {
                    choices.retain(|scope: &&[usize], _| {
                        *scope == *owner || !scope.starts_with(owner)
                    });
                    if let Some((_, binding, _)) =
                        counters.iter().find(|(scope, _, _)| scope == owner)
                    {
                        vars.insert(*binding, Initial::Known(Value::Int(pass.index)));
                    }
                    // SPEC-05：分段省略的轮次也更新开关。与只读计数器不同，它的末值要留在循环外。
                    if let Some((key, value)) = pass.gate {
                        vars.insert(
                            self.variable_key(owner, key),
                            Initial::Known(Value::Int(value)),
                        );
                    }
                    skip_until = 0;
                    left = *first;
                } else {
                    repeat = None;
                    if left == 0 {
                        break;
                    }
                }
            }
            left -= 1;
            let (pc, ins, reads) = assignments[left].clone();
            if pc < skip_until {
                continue;
            }
            // SPEC-05/30：沿语句地址进出 FOR 作用域。NEXT、BREAK（含多层）后都恢复同侧外层变量，
            // 不把循环里的计数值带到下一条声明，也不拿外层旧值当循环中的下标或分母。
            while let Some(&(owner, _, _)) = counters.last() {
                if ins.address.starts_with(owner) {
                    break;
                }
                let (_, binding, previous) = counters.pop()?;
                if let Some(old) = previous {
                    vars.insert(binding, old);
                } else {
                    vars.remove(&binding);
                }
            }
            let mut certain = pc >= uncertain_until;
            let mut repeated: Option<&[usize]> = None;
            for depth in (2..ins.address.len() / 2 * 2).step_by(2) {
                let owner = &ins.address[..depth];
                // SPEC-05：分支一旦选定，内部即使改写了条件变量也不能再进入同层 ELSE。
                let choice = choices.entry(owner).or_insert_with(|| {
                    let choice = self.initial_branch(
                        owner,
                        &vars,
                        repeated.and_then(|outer| loop_writes.get(outer)),
                        &relevant,
                    )?;
                    let choice = if let InitialBranch::Passes(indices) = choice {
                        let mut passes = indices.into_iter();
                        let first = passes.next()?.index;
                        repeat = Some((owner, left + 1, passes));
                        InitialBranch::Single(first)
                    } else {
                        choice
                    };
                    // SPEC-05：多轮条件可能读到上一轮末尾的赋值。只在条件读到这些变量时丢弃
                    // 常量推断，不改外部实际值，避免 CONTINUE 跳过的赋值仍能改变循环后的分母。
                    if matches!(choice, InitialBranch::Repeated) && repeated.is_none() {
                        let (writes, stable) =
                            self.loop_dependencies(owner, name, &needed, &relevant)?;
                        if stable {
                            repeat = Some((owner, left + 1, vec![LoopPass::default()].into_iter()));
                            return Some(InitialBranch::Single(0));
                        }
                        loop_writes.insert(owner, writes);
                    }
                    let (kind, test) = head(&self.signatures[owner]);
                    if kind == "FOR"
                        && let Some((key, _)) = loop_counter(test)
                    {
                        let binding = self.variable_key(owner, key);
                        let value = match choice {
                            InitialBranch::Single(first) => Initial::Known(Value::Int(first)),
                            _ => Initial::DynamicInt,
                        };
                        counters.push((owner, binding, vars.insert(binding, value)));
                    }
                    Some(choice)
                });
                match choice.as_ref()? {
                    InitialBranch::Selected(arm) if *arm == ins.address[depth] => {}
                    InitialBranch::Single(_) => {}
                    InitialBranch::Repeated => {
                        repeated.get_or_insert(owner);
                    }
                    InitialBranch::Dynamic => certain = false,
                    _ => continue 'assignment,
                }
            }
            if let Op::Jump(to) = ins.op {
                if certain {
                    skip_until = to;
                } else {
                    uncertain_until = uncertain_until.max(to);
                }
                continue;
            }
            if let Some(writes) = calls.get(&pc) {
                // SPEC-05/09：调用正常返回也可能使唯一声明被跳过。只在无条件调用时传播确定值，
                // 短路、跳转或动态实参不能沿用调用前的真值。单 $ 的局部写入不能新建入口变量。
                let direct = if certain && repeated.is_none() {
                    match self.expression_calls(pc, &vars) {
                        Some(false) => continue,
                        Some(true) => true,
                        None => false,
                    }
                } else {
                    false
                };
                // SPEC-05/09：IF 先读取左值再调用。函数可改变后续条件，却不能用新值
                // 重选当前分支，尤其不能将返回值未知的调用当成必然进入声明的依据。
                if direct && ins.address.len() % 2 == 1 {
                    let owner = &ins.address[..ins.address.len() - 1];
                    choices
                        .entry(owner)
                        .or_insert_with(|| self.initial_branch(owner, &vars, None, &relevant));
                }
                for (write, constant) in writes {
                    let (key, op, rhs) = assignment(&self.signatures[&write.address])?;
                    let binding = self.variable_key(&write.address, key);
                    let old = vars.get(&binding).cloned();
                    if !key.starts_with("$$")
                        && old.is_none()
                        && !self.import_globals.contains(&(binding.0, key.to_owned()))
                    {
                        continue;
                    }
                    if key.starts_with('_') {
                        return None;
                    }
                    // SPEC-05/09：同一右值里调用前读到的变量已经入栈，不能用函数刚写的新值
                    // 重算左侧短路条件来证明后续声明必达。其它语句仍然使用调用后的值。
                    if direct && ins.address.len() % 2 == 0 && reads.clone().any(|k| k == binding) {
                        earlier_reads
                            .entry(&ins.address)
                            .or_default()
                            .insert(binding);
                    }
                    // SPEC-09/30：即使值会在换队首时改写，根变量的类型仍不能由函数改变。
                    // 动态路径只保留已知类型，不能让默认的开关数值决定另一项声明是否可达。
                    let overridden = !binding.0 && (key == name || inputs.contains(&key));
                    let mut value = if direct && *constant {
                        let value = self.initial_value(
                            expr::parse(rhs).ok()?,
                            &vars,
                            false,
                            &write.address,
                            None,
                        )?;
                        if op != "=" {
                            old.clone()
                                .unwrap_or(Initial::Known(Value::Int(0)))
                                .binary(op.trim_end_matches('='), value, false)?
                        } else {
                            value
                        }
                    } else {
                        old.clone().map_or(Initial::DynamicInt, Initial::shape)
                    };
                    if old.is_some_and(|prior| !prior.same_type(&value)) {
                        return None;
                    }
                    // SPEC-05/09：只有可证明的条件终值才可决定后续分支。其他循环仅保留类型，
                    // 不用首轮代替离开循环的那一轮，也不影响后续确实执行的独立覆盖。
                    if direct
                        && *constant
                        && let Some(test) = self.while_test(ins)
                    {
                        value = self
                            .while_exit_value(pc, test, write, &value, &relevant, &vars)
                            .unwrap_or_else(|| value.shape());
                    }
                    if overridden {
                        value = value.shape();
                    }
                    vars.insert(binding, value);
                }
                continue;
            }
            let (key, op, rhs) = assignment(self.signatures.get(&ins.address)?)?;
            // SPEC-05/09：入口只覆盖自身开关，库内单 $ 仍可独立参与共享参数的初值计算。
            let binding = self.variable_key(&ins.address, key);
            if counters.iter().any(|(_, counter, _)| *counter == binding) {
                // SPEC-30：运行时的循环计数变量只读，不能用来接收自动化参数。
                return None;
            }
            // SPEC-05：反复赋同一个常量或复制外部不变的值，循环后仍确定。循环内改写过的变量
            // 不能用第一轮代替末轮，且反复执行的只读赋值本身就会失败。
            if let Some(owner) = repeated {
                if key.starts_with('_') {
                    return None;
                }
                certain &= op == "=" && reads.clone().all(|key| !loop_writes[owner].contains(&key));
            }
            // SPEC-05：直接常量仍复用真实运算，反复组合既有集合时保留下标与长度而不展开。
            let materialize = binding == (false, name)
                || reads
                    .filter(|read| {
                        matches!(
                            vars.get(read),
                            Some(Initial::Known(Value::Array(_) | Value::Text(_)))
                        )
                    })
                    .nth(1)
                    .is_none();
            let changed = earlier_reads.remove(ins.address.as_slice());
            let mut value = self.initial_value(
                expr::parse(rhs).ok()?,
                &vars,
                materialize,
                &ins.address,
                changed.as_ref(),
            )?;
            if op != "=" {
                let mut previous = vars
                    .get(&binding)
                    .cloned()
                    .unwrap_or(Initial::Known(Value::Int(0)));
                if changed.is_some_and(|keys| keys.contains(&binding)) {
                    previous = previous.shape();
                }
                value = previous.binary(op.trim_end_matches('='), value, materialize)?;
            }
            if let Some(old) = vars.get(&binding)
                && (key.starts_with('_') || !value.same_type(old))
            {
                // SPEC-05/09：只读参数在分支中再次赋值也可能终止任务。单 `$` 开关允许后续同型写入。
                return None;
            }
            if binding == (false, name) {
                if !value.integer() {
                    return None;
                }
                if initializer.is_none() {
                    // SPEC-05/09：未确定会执行的分支不能作为唯一声明，导入库也不能先消耗初值。
                    if !certain || ins.address[0] + 1 != self.units.len() || op != "=" {
                        return None;
                    }
                    initializer = Some(rhs);
                }
            }
            // SPEC-05：动态条件中的写入不一定发生，注入值也未在启动时确定。不能拿某条路径的
            // 常量或未覆盖的原值替代真实运行值，尤其不能据此拒绝合法的除数或数组下标。
            if !certain || binding == (false, name) || (!binding.0 && inputs.contains(&key)) {
                value = value.shape();
            }
            vars.insert(binding, value);
        }
        initializer
    }

    // SPEC-05：按只读计数器或每轮等量增减的开关与常量的比较边界分段。
    // 无法证明变化规律时交给原有的依赖检查，不按循环长度展开脚本。
    fn write_passes(
        &self,
        owner: &[usize],
        bounds: Option<[i64; 3]>,
        relevant: &BTreeSet<usize>,
        vars: &BTreeMap<(bool, &str), Initial>,
    ) -> Option<InitialBranch<'_>> {
        let counter = bounds
            .and_then(|_| loop_counter(head(&self.signatures[owner]).1))
            .map(|(key, _)| key);
        let [first, last, step] = bounds.unwrap_or([0, 0, 1]);
        let count = (last - first) / step + 1;
        let mut cuts = BTreeSet::from([0, count]);
        let start = self.positions[&(owner.to_vec(), 0)];
        let body = self
            .code
            .iter()
            .enumerate()
            .skip(start)
            .take_while(|(_, ins)| ins.address.starts_with(owner));
        let mut actions = Vec::new();
        let mut guards = BTreeSet::new();
        for (pc, ins) in body.clone() {
            if ins.address.len() > owner.len()
                && (relevant.contains(&pc)
                    || matches!(ins.op, Op::Jump(to) if self.code[to].address == owner))
            {
                actions.push(ins);
                for depth in (owner.len() + 2..ins.address.len()).step_by(2) {
                    guards.insert(&ins.address[..depth]);
                }
            }
        }
        let simple = owner.len() == 2
            && bounds.is_some()
            && guards
                .iter()
                .all(|guard| head(&self.signatures[*guard]).0 == "IF");
        // SPEC-05/09：若现有分段检查的三轮（首次、跨轮、重复写）已覆盖全程，就按每轮
        // 实际值选择分支，不要求反馈变量单调。提前退出仍须按跳转目的地单独判定。
        if simple
            && count <= 3
            && actions.iter().all(|ins| {
                matches!(ins.op, Op::Set(_))
                    || (matches!(ins.op, Op::Jump(_))
                        && head(&self.signatures[&ins.address]).0 == "CONTINUE")
            })
        {
            return Some(InitialBranch::Passes(
                (0..count)
                    .map(|at| LoopPass {
                        index: (first + step * at) as i32,
                        gate: None,
                    })
                    .collect(),
            ));
        }
        // SPEC-05：除常量赋值外，只推导一个每轮必经、且没有其它写入的等差变量。
        // 同名计数器只读。跳过更新或发生整数回绕后，比较边界不再能按等差数列计算。
        let mut updates = actions.iter().copied().filter(|ins| match ins.op {
            Op::Jump(_) => false,
            Op::Set(_) => !assignment(&self.signatures[&ins.address])
                .is_some_and(|(_, op, rhs)| op == "=" && rhs.parse::<i32>().is_ok()),
            _ => true,
        });
        let update = updates.next();
        let gate = update.and_then(|ins| {
            let Op::Set(key) = &ins.op else { return None };
            if updates.next().is_some()
                || !key.starts_with('$')
                || Some(key.as_str()) == counter
                || ins.address.len() != owner.len() + 2
                || actions.iter().any(|other| match &other.op {
                    Op::Set(k) => k == key && other.address != ins.address,
                    Op::Jump(_) if other.address < ins.address => {
                        head(&self.signatures[&other.address]).0 == "CONTINUE"
                    }
                    _ => false,
                })
            {
                return None;
            }
            let binding = self.variable_key(owner, key.as_str());
            let Initial::Known(Value::Int(value)) = vars.get(&binding)? else {
                return None;
            };
            let initial = i64::from(*value);
            let delta = loop_increment(&self.signatures[&ins.address])?;
            i32::try_from(initial.checked_add(delta.checked_mul(count)?)?).ok()?;
            Some((key.as_str(), initial, delta, &ins.address))
        });
        // SPEC-05：长区间内，若右值只读取不变的入口值或无条件覆盖的常量，第二轮起复制值
        // 就已稳定。计数器、反馈链和可被跳过的覆盖不具备此性质，不能按前三轮外推。
        let stable_copies = || {
            let mut sources = BTreeSet::new();
            let mut changing = BTreeSet::new();
            for ins in &actions {
                let Op::Set(key) = &ins.op else { return false };
                let Some((_, "=", rhs)) = assignment(&self.signatures[&ins.address]) else {
                    return false;
                };
                if rhs.parse::<i32>().is_err() {
                    let Ok(Expr::Read(source)) = expr::parse(rhs) else {
                        return false;
                    };
                    sources.insert(source);
                } else if ins.address.len() == owner.len() + 2 {
                    continue;
                }
                changing.insert(key.as_str());
            }
            sources
                .iter()
                .all(|s| Some(s.as_str()) != counter && !changing.contains(s.as_str()))
        };
        let copied = simple && update.is_some() && gate.is_none() && stable_copies();
        let fixed = simple && (update.is_none() || gate.is_some() || copied);
        let gate = gate.filter(|_| fixed);
        if gate.is_some() {
            cuts.insert(count - 1);
        }
        let condition_keys: BTreeSet<_> = body
            .clone()
            .filter_map(|(_, ins)| match &ins.op {
                Op::Read(key)
                    if ins.address.len() % 2 == 1
                        && guards.contains(&ins.address[..ins.address.len() - 1]) =>
                {
                    Some(key)
                }
                _ => None,
            })
            .collect();
        for (_, ins) in body {
            match &ins.op {
                // SPEC-05：只为控制相关写入或跳转的 IF、ELIF 分段，忽略单独更新统计的分支。
                Op::Branch { .. }
                    if ins.address.len() % 2 == 1
                        && guards.contains(&ins.address[..ins.address.len() - 1]) =>
                {
                    let (key, value) = match expr::parse(self.signatures.get(&ins.address)?).ok()? {
                        Expr::Value(_) => continue,
                        Expr::Read(key) => (key, 0),
                        Expr::Binary(op, a, b)
                            if matches!(op.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=") =>
                        {
                            match (*a, *b) {
                                // SPEC-05/09：只有计数器或等差开关在变，另一侧须是已知且全程不变的整数。
                                // 不用空环境求值。计数器遮蔽、调用、跳转或注入值都不能拿旧值推算分界。
                                (Expr::Read(a), Expr::Read(b)) if fixed => {
                                    let advances = |k: &str| {
                                        counter == Some(k) || gate.is_some_and(|g| g.0 == k)
                                    };
                                    let (key, bound) = if advances(&a) { (a, b) } else { (b, a) };
                                    let invariant = actions.iter().all(
                                        |action| matches!(&action.op, Op::Set(k) if k != &bound),
                                    );
                                    if !advances(&key) || advances(&bound) || !invariant {
                                        return None;
                                    }
                                    let Initial::Known(Value::Int(value)) =
                                        vars.get(&self.variable_key(owner, bound.as_str()))?
                                    else {
                                        return None;
                                    };
                                    (key, i64::from(*value))
                                }
                                (Expr::Read(key), other) | (other, Expr::Read(key)) => {
                                    (key, integer_literal(other)?)
                                }
                                _ => return None,
                            }
                        }
                        _ => return None,
                    };
                    // SPEC-05：比较位于增减之后就要用本轮新值。其余开关可决定循环外
                    // 使用的常量，但不能回写循环条件，否则第二轮不代表后续各轮。
                    let at = if Some(key.as_str()) == counter {
                        (value - first) / step
                    } else if let Some((_, initial, delta, site)) = gate.filter(|g| g.0 == key) {
                        (value - initial) / delta - i64::from(ins.address > *site)
                    } else {
                        if fixed
                            && actions.iter().all(|action| {
                                !action
                                    .address
                                    .starts_with(&ins.address[..ins.address.len() - 1])
                                    || matches!(&action.op, Op::Set(key) if key.starts_with('_') || !condition_keys.contains(key))
                            })
                        {
                            continue;
                        }
                        return None;
                    };
                    // 与终点一样先在 i64 中算轮次。分界值不一定命中，前后两侧也要分别检查。
                    cuts.extend([at, at + 1].into_iter().filter(|k| (0..count).contains(k)));
                }
                _ => {}
            }
        }
        // SPEC-05：分段内计数器和等差开关的比较结果不变。常量在下一轮可见，再经一次
        // 复制则可能到第三轮才读到，必须再检查一轮以排除重复声明。等差开关另保留末轮。
        let pass = |at| LoopPass {
            index: (first + step * at) as i32,
            gate: gate.map(|(key, initial, delta, _)| (key, (initial + delta * at) as i32)),
        };
        let mut passes = Vec::new();
        let mut only = None;
        let mut cuts = cuts.into_iter().peekable();
        while let Some(at) = cuts.next()
            && let Some(&end) = cuts.peek()
        {
            let current = pass(at).index;
            let mut inputs = BTreeMap::new();
            if let Some(key) = counter {
                inputs.insert(
                    self.variable_key(owner, key),
                    Initial::Known(Value::Int(current)),
                );
            }
            if fixed {
                passes.push(pass(at));
            }
            let mut writes = false;
            'action: for ins in &actions {
                if fixed && !matches!(ins.op, Op::Jump(_)) {
                    continue;
                }
                if let Some((key, initial, delta, site)) = gate {
                    let value = initial + delta * (at + i64::from(ins.address > *site));
                    inputs.insert(
                        self.variable_key(owner, key),
                        Initial::Known(Value::Int(value as i32)),
                    );
                }
                for depth in (owner.len() + 2..ins.address.len()).step_by(2) {
                    let guard = &ins.address[..depth];
                    if head(&self.signatures[guard]).0 != "IF" {
                        return None;
                    }
                    match self.initial_branch(guard, &inputs, None, relevant)? {
                        InitialBranch::Selected(arm) if arm == ins.address[depth] => {}
                        InitialBranch::Selected(_) | InitialBranch::Skipped => continue 'action,
                        _ => return None,
                    }
                }
                if matches!(ins.op, Op::Jump(_)) {
                    match head(&self.signatures[&ins.address]).0.as_str() {
                        "BREAK" if fixed => {
                            return Some(InitialBranch::Passes(passes));
                        }
                        "BREAK" => return only.map(InitialBranch::Single),
                        "CONTINUE" => break,
                        _ => return None,
                    }
                }
                if !writes {
                    if only.is_some() {
                        return None;
                    }
                    only = Some(current);
                    writes = true;
                }
            }
            if fixed {
                passes.extend((at + 1..end).take(2 + usize::from(copied)).map(pass));
            }
            if writes && (bounds.is_none() || end - at > 1) {
                return None;
            }
        }
        if fixed {
            Some(InitialBranch::Passes(passes))
        } else {
            only.map(InitialBranch::Single)
        }
    }

    // SPEC-05：按编译器的分支地址选择真正会运行的赋值。只解释纯条件，不执行脚本来试探设备，
    // 也不逐次展开可能无限次的循环。已知空循环不产生写入，多次循环的最终值留给执行器。
    fn initial_branch(
        &self,
        owner: &[usize],
        vars: &BTreeMap<(bool, &str), Initial>,
        changing: Option<&BTreeSet<(bool, &str)>>,
        relevant: &BTreeSet<usize>,
    ) -> Option<InitialBranch<'_>> {
        use InitialBranch::{Dynamic, Repeated, Selected, Single, Skipped};
        let evaluate =
            |text: &str| self.initial_value(expr::parse(text).ok()?, vars, true, owner, changing);
        let (kind, test) = head(&self.signatures[owner]);
        Some(match kind.as_str() {
            "IF" => {
                // 与 conditional 的布局相同，偶数是条件，紧跟的奇数是该段正文。
                let mut gate = 0;
                while let Some(text) = self.signatures.get(&child(owner, gate)) {
                    if text == "ELSE" {
                        return Some(Selected(gate + 1));
                    }
                    match evaluate(text)?.truth() {
                        Some(true) => return Some(Selected(gate + 1)),
                        Some(false) => gate += 2,
                        None => return Some(Dynamic),
                    }
                }
                Skipped
            }
            // SPEC-05：先确认实际进入循环。空范围、未知条件即使有 BREAK 也不能证明声明执行过。
            "WHILE" => match evaluate(test)?.truth() {
                Some(false) => Skipped,
                Some(true) => self
                    .write_passes(owner, None, relevant, vars)
                    .unwrap_or(Dynamic),
                _ => Dynamic,
            },
            "FOR" if test.is_empty() => self
                .write_passes(owner, None, relevant, vars)
                .unwrap_or(Dynamic),
            "FOR" => {
                // SPEC-05：与 LoopTest 一样包含终点，支持负步长。多次循环只检查条件分界。
                let (first, last, step) =
                    loop_range(test).map_or(("1", test, "1"), |(_, values)| values);
                let mut bounds = [0_i64; 3];
                for (slot, value) in bounds.iter_mut().zip([first, last, step]) {
                    *slot = match evaluate(value)? {
                        Initial::Known(Value::Int(n)) => i64::from(n),
                        Initial::DynamicInt => return Some(Dynamic),
                        _ => return None,
                    };
                }
                let [first, last, step] = bounds;
                if step == 0 {
                    return None;
                }
                let within = |v| if step > 0 { v <= last } else { v >= last };
                if !within(first) {
                    Skipped
                } else if within(first + step) {
                    self.write_passes(owner, Some(bounds), relevant, vars)
                        .unwrap_or(Repeated)
                } else {
                    Single(first as i32)
                }
            }
            _ => Dynamic,
        })
    }

    // SPEC-05：沿用 ECS 表达式树和运行时的纯运算。动态整数只检查类型，不伪造时间或标签分值。
    fn initial_value(
        &self,
        expr: Expr,
        vars: &BTreeMap<(bool, &str), Initial>,
        materialize: bool,
        address: &[usize],
        changing: Option<&BTreeSet<(bool, &str)>>,
    ) -> Option<Initial> {
        use Initial::{Array, DynamicBool, DynamicDouble, DynamicInt, Known, Text};
        let evaluate = |e| self.initial_value(e, vars, materialize, address, changing);
        Some(match expr {
            Expr::Value(v) => Known(v),
            Expr::Read(key) if key.starts_with('@') || key.eq_ignore_ascii_case("$$TIME") => {
                DynamicInt
            }
            Expr::Read(key) => {
                let binding = self.variable_key(address, key.as_str());
                let value = vars.get(&binding).cloned().unwrap_or(Known(Value::Int(0)));
                if changing.is_some_and(|set| set.contains(&binding)) {
                    value.shape()
                } else {
                    value
                }
            }
            Expr::Unary(op, value) => match evaluate(*value)? {
                Known(v) => Known(expr::unary(&op, v).ok()?),
                _ if op == "not" => DynamicBool,
                DynamicInt => DynamicInt,
                DynamicDouble if op == "-" || op == "+" => DynamicDouble,
                _ => return None,
            },
            // SPEC-05：条件的短路与解释器 Op::Branch 一致，已跳过的右侧不得导致误拒。
            Expr::Binary(op, a, b) if op == "and" || op == "or" => match evaluate(*a)?.truth() {
                Some(left) if left == (op == "or") => Known(Value::Bool(left)),
                Some(_) => evaluate(*b)?
                    .truth()
                    .map_or(DynamicBool, |v| Known(Value::Bool(v))),
                None => DynamicBool,
            },
            Expr::Binary(op, a, b) => evaluate(*a)?.binary(&op, evaluate(*b)?, materialize)?,
            // SPEC-05：元素可以是设备读数，字面数组的长度仍然固定。直接声明的元素须同型。
            Expr::Array(items) => items
                .into_iter()
                .try_fold(Known(Value::Array(Vec::new())), |a, e| {
                    a.append(evaluate(e)?, materialize)
                })?,
            Expr::Index(v, index) => {
                let value = evaluate(*v)?;
                match evaluate(*index)? {
                    Known(Value::Int(i)) => value.element(usize::try_from(i).ok()?)?,
                    DynamicInt => value.element(0)?.shape(),
                    _ => return None,
                }
            }
            Expr::Slice(v, start, end) => {
                let bound =
                    |b: Option<Box<Expr>>| b.map_or(Some(Known(Value::Void)), |e| evaluate(*e));
                let (v, a, b) = (evaluate(*v)?, bound(start)?, bound(end)?);
                v.slice(a, b)?
            }
            Expr::Call(name, args) => {
                let mut args = args.into_iter();
                match name.to_ascii_uppercase().as_str() {
                    "LEN" => match evaluate(args.next()?)? {
                        Known(v) => Known(length_value(&v).ok()?),
                        Text(n) | Array(n, _) => {
                            n.map_or(DynamicInt, |n| Known(Value::Int(n as i32)))
                        }
                        _ => return None,
                    },
                    "APPEND" => {
                        evaluate(args.next()?)?.append(evaluate(args.next()?)?, materialize)?
                    }
                    "RAND" => {
                        if let Some(arg) = args.next()
                            && !evaluate(arg)?.integer()
                        {
                            return None;
                        }
                        DynamicInt
                    }
                    "TIME" => DynamicInt,
                    _ => {
                        // SPEC-05：编译器已核对参数个数。与真实调用共用形参类型转换，不能因返回
                        // INT 就跳过必然失败的实参，也不能为预检执行带按键的函数体。
                        let function = self.functions.get(&name)?;
                        for (arg, (_, kind)) in args.zip(&function.parameters) {
                            match evaluate(arg)? {
                                Known(value) => {
                                    declared(value, kind).ok()?;
                                }
                                _ if kind == "STRING" => {}
                                DynamicInt if kind == "INT" || kind == "PTR" => {}
                                DynamicBool if kind == "BOOL" => {}
                                DynamicDouble if kind == "DOUBLE" => {}
                                Array(..) if kind.ends_with("[]") => {}
                                _ => return None,
                            }
                        }
                        match function.returns.as_str() {
                            "INT" => DynamicInt,
                            "BOOL" => DynamicBool,
                            "DOUBLE" => DynamicDouble,
                            "STRING" => Text(None),
                            _ => return None,
                        }
                    }
                }
            }
        })
    }
}

// SPEC-05：恢复被分段省略的轮次时，计数器和可变开关要各自恢复到当前轮初值。
#[derive(Default)]
struct LoopPass<'a> {
    index: i32,
    gate: Option<(&'a str, i32)>,
}

enum InitialBranch<'a> {
    Passes(Vec<LoopPass<'a>>),
    Selected(usize),
    Single(i32),
    Repeated,
    Skipped,
    Dynamic,
}

#[derive(Clone)]
enum Initial {
    Known(Value),
    DynamicInt,
    DynamicBool,
    DynamicDouble,
    Text(Option<usize>),
    Array(Option<usize>, Rc<Elements>),
}

// SPEC-05/09：预检不能展开 $a = $a + $a，也不能把后半段误当作首元素。
// 拼接与切片只共享原数组，沿确定下标查找时每层只走一侧。动态切片沿用元素类型。
enum Elements {
    Items(Vec<Initial>),
    Join(usize, Initial, Initial),
    Slice(Initial, usize),
    Dynamic(Option<Initial>),
}

impl Initial {
    // SPEC-05：压缩保存的文本和集合仍能按实际长度判断真假，未知长度不等于空。
    fn truth(&self) -> Option<bool> {
        match self {
            Self::Known(v) => Some(v.truth()),
            Self::Array(len, _) | Self::Text(len) => len.map(|n| n != 0),
            Self::DynamicInt | Self::DynamicBool | Self::DynamicDouble => None,
        }
    }

    fn share_array(self) -> Self {
        match self {
            Self::Known(Value::Array(items)) => Self::Array(
                Some(items.len()),
                Rc::new(Elements::Items(
                    items.into_iter().map(Self::Known).collect(),
                )),
            ),
            other => other,
        }
    }

    // SPEC-05：动态下标不能把首元素的数值当作实际读数，尤其不能据此判定分母为零。
    fn shape(self) -> Self {
        match self {
            Self::Known(Value::Text(_)) | Self::Text(_) => Self::Text(None),
            Self::Known(Value::Array(_)) | Self::Array(_, _) => Self::Array(
                None,
                Rc::new(Elements::Dynamic(self.element(0).map(Self::shape))),
            ),
            Self::Known(Value::Int(_)) => Self::DynamicInt,
            Self::Known(Value::Bool(_)) => Self::DynamicBool,
            Self::Known(Value::Double(_)) => Self::DynamicDouble,
            other => other,
        }
    }

    fn element(&self, mut index: usize) -> Option<Self> {
        let mut source = self;
        loop {
            match source {
                Self::Known(value) => {
                    return Some(Self::Known(
                        index_value(value.clone(), index.try_into().ok()?).ok()?,
                    ));
                }
                Self::Text(len) => {
                    return len.is_none_or(|n| index < n).then_some(Self::Text(Some(1)));
                }
                Self::Array(len, data) if len.is_none_or(|n| index < n) => match data.as_ref() {
                    Elements::Items(items) => return items.get(index).cloned(),
                    Elements::Dynamic(element) => return element.clone(),
                    Elements::Join(split, left, right) => {
                        if index < *split {
                            source = left;
                        } else {
                            index -= split;
                            source = right;
                        }
                    }
                    Elements::Slice(array, start) => {
                        index += start;
                        source = array;
                    }
                },
                _ => return None,
            }
        }
    }

    fn slice(self, start: Self, end: Self) -> Option<Self> {
        // SPEC-05：与运行时一样按字符或元素计数，左闭右开。仅未知的边界留到执行时判断。
        let len = match &self {
            Self::Known(Value::Text(s)) => Some(s.chars().count()),
            Self::Known(Value::Array(items)) => Some(items.len()),
            Self::Array(len, _) | Self::Text(len) => *len,
            _ => return None,
        };
        let bound = |v, default| match v {
            Self::Known(Value::Void) => Some(default),
            Self::DynamicInt => Some(None),
            Self::Known(Value::Int(n)) => {
                let n = usize::try_from(n).ok()?;
                len.is_none_or(|length| n <= length).then_some(Some(n))
            }
            _ => None,
        };
        if let (Self::Known(value), Self::Known(a), Self::Known(b)) = (&self, &start, &end) {
            return Some(Self::Known(
                slice_value(value.clone(), a.clone(), b.clone()).ok()?,
            ));
        }
        let (Some(a), Some(b)) = (bound(start, Some(0))?, bound(end, len)?) else {
            return Some(self.shape());
        };
        let n = b.checked_sub(a)?;
        Some(match self {
            Self::Array(_, _) => Self::Array(Some(n), Rc::new(Elements::Slice(self, a))),
            _ => Self::Text(Some(n)),
        })
    }

    fn integer(&self) -> bool {
        matches!(self, Self::Known(Value::Int(_)) | Self::DynamicInt)
    }

    fn text(&self) -> bool {
        matches!(self, Self::Text(_) | Self::Known(Value::Text(_)))
    }

    fn same_type(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Array(_, _) | Self::Known(Value::Array(_)),
                Self::Array(_, _) | Self::Known(Value::Array(_)),
            ) => true,
            (Self::Known(a), Self::Known(b)) => {
                std::mem::discriminant(a) == std::mem::discriminant(b)
            }
            (Self::DynamicBool, Self::DynamicBool | Self::Known(Value::Bool(_)))
            | (Self::Known(Value::Bool(_)), Self::DynamicBool)
            | (Self::DynamicDouble, Self::DynamicDouble | Self::Known(Value::Double(_)))
            | (Self::Known(Value::Double(_)), Self::DynamicDouble) => true,
            _ => self.integer() && other.integer() || self.text() && other.text(),
        }
    }

    fn append(self, item: Self, materialize: bool) -> Option<Self> {
        let (array, item) = match (self, item) {
            (Self::Known(a), Self::Known(v)) if materialize => {
                return Some(Self::Known(append_value(a, v).ok()?));
            }
            pair => pair,
        };
        // SPEC-05：APPEND 与运行时一样按首元素检查类型，普通加号拼接允许两端类型不同。
        if array
            .element(0)
            .is_some_and(|first| !first.same_type(&item))
        {
            return None;
        }
        array.binary(
            "+",
            Self::Array(Some(1), Rc::new(Elements::Items(vec![item]))),
            false,
        )
    }

    fn binary(self, op: &str, right: Self, materialize: bool) -> Option<Self> {
        // SPEC-05：短路和比较结果为布尔值，动态除数不能当成常量零拒绝，但常量除零必然失败。
        if matches!(op, "and" | "or") {
            return None;
        }
        let (left, right) = match (self, right) {
            (Self::Known(a), Self::Known(b)) if materialize => {
                return Some(Self::Known(expr::binary(op, a, b).ok()?));
            }
            (a, b) if op == "+" => (a.share_array(), b.share_array()),
            pair => pair,
        };
        // SPEC-05：长度按 Unicode 字符数相加，既可校验 LEN 分母，也不复制自拼接后的文本。
        if op == "+" && left.text() && right.text() || op == "&" && (left.text() || right.text()) {
            let width = |v: &Self| match v {
                Self::Known(v) => Some(v.to_string().chars().count()),
                Self::Text(n) => *n,
                _ => None,
            };
            let len = width(&left)
                .zip(width(&right))
                .and_then(|(a, b)| a.checked_add(b));
            return Some(Self::Text(len));
        }
        if op == "+"
            && let (Self::Array(a, _), Self::Array(b, _)) = (&left, &right)
        {
            if *a == Some(0) {
                return Some(right);
            }
            if *b == Some(0) {
                return Some(left);
            }
            if let (Some(split), Some(n)) = (*a, *b)
                && let Some(len) = split.checked_add(n)
            {
                return Some(Self::Array(
                    Some(len),
                    Rc::new(Elements::Join(split, left, right)),
                ));
            }
            // SPEC-05：动态切片或长度超出本机可表示范围时只沿用元素类型，不猜测索引或报越界。
            return Some(if left.element(0).is_some() {
                left.shape()
            } else {
                right.shape()
            });
        }
        match (left, right) {
            (Self::Known(a), Self::Known(b)) => Some(Self::Known(expr::binary(op, a, b).ok()?)),
            _ if matches!(op, "==" | "!=") => Some(Self::DynamicBool),
            // SPEC-05：有动态值时也须遵守解释器的比较类型，NOT 的布尔结果不能与整数比大小。
            (a, b) if matches!(op, "<" | "<=" | ">" | ">=") => {
                let number = |v: &Self| {
                    v.integer() || matches!(v, Self::Known(Value::Double(_)) | Self::DynamicDouble)
                };
                (a.text() && b.text() || number(&a) && number(&b)).then_some(Self::DynamicBool)
            }
            (_, Self::Known(Value::Int(0))) if matches!(op, "/" | "\\" | "%") => None,
            (a, b)
                if a.integer()
                    && b.integer()
                    && !matches!(op, "==" | "!=" | "<" | "<=" | ">" | ">=") =>
            {
                Some(Self::DynamicInt)
            }
            _ => None,
        }
    }
}

/// 编译不含导入的脚本文本。`file` 用于原文定位。解析失败返回对应行和原因。
/// 带有 `IMPORT` 的脚本应先打包，再调用 `compile_bundle`。
pub fn compile_text(file: &str, text: &str) -> Result<ScriptProgram, ScriptError> {
    compile_bundle(&ScriptBundle::standalone(file, text))
}

fn single_dollar(name: &str) -> bool {
    name.starts_with('$') && !name.starts_with("$$")
}

/// 编译内存包中的依赖和入口，定位信息保留包内文件名及物理行号。
/// 已确认损坏的标签在编译时失败。尚未配置的标签仍在执行到相应表达式时检查求值结果。
pub fn compile_bundle(bundle: &ScriptBundle) -> Result<ScriptProgram, ScriptError> {
    let mut builder = Builder {
        program: ScriptProgram {
            code: Vec::new(),
            signatures: BTreeMap::new(),
            positions: BTreeMap::new(),
            functions: BTreeMap::new(),
            units: bundle
                .libraries
                .iter()
                .map(|(name, _)| name.clone())
                .chain(std::iter::once(bundle.entry.clone()))
                .collect(),
            labels: BTreeSet::new(),
            import_globals: BTreeSet::new(),
        },
        phases: BTreeMap::new(),
        unresolved: Vec::new(),
    };
    let available: BTreeSet<_> = bundle
        .libraries
        .iter()
        .map(|(name, _)| name.to_ascii_lowercase())
        .collect();
    for (i, (name, doc)) in bundle
        .libraries
        .iter()
        .map(|(name, doc)| (name, doc))
        .chain(std::iter::once((&bundle.entry, &bundle.main)))
        .enumerate()
    {
        let lines = doc
            .text()
            .trim_start_matches('\u{feff}')
            .lines()
            .enumerate()
            .filter_map(|(i, text)| {
                let text = strip_comment(text).trim();
                (!text.is_empty()).then_some(Line {
                    text,
                    number: (i + 1) as u32,
                })
            })
            .collect();
        let mut unit = Unit {
            lines,
            file: name,
            cursor: 0,
            builder: &mut builder,
            loops: Vec::new(),
            locals: Vec::new(),
            in_function: false,
            available: &available,
            depth: 0,
        };
        unit.emit(&vec![i], &unit.loc(1), Op::Mark);
        unit.block(&[i], &[])?;
        if i == bundle.libraries.len() {
            unit.emit(&vec![i], &unit.loc(1), Op::Halt);
        }
    }
    // SPEC-30：原版在顶层声明处理完后才校验函数体。只拒绝误读另一侧单 $ 的脚本，
    // 不改变无 IMPORT 或两边都未声明时的兼容行为，也不把复合赋值当成首次声明。
    for (pc, in_function) in builder.unresolved {
        let ins = &builder.program.code[pc];
        let Op::Read(name) = &ins.op else {
            unreachable!()
        };
        let mut key = builder.program.variable_key(&ins.address, name.clone());
        if in_function && builder.program.import_globals.contains(&key) {
            continue;
        }
        key.0 = !key.0;
        if builder.program.import_globals.contains(&key) {
            return Err(ScriptError::new(
                "SCRIPT_COMPILE",
                format!("找不到变量 {name}"),
                &ins.location,
            ));
        }
    }
    for ins in &builder.program.code {
        if let Op::Call(name, argc) = &ins.op {
            let arity = match name.to_ascii_uppercase().as_str() {
                "WAIT" | "PRINT" | "RAND" => Some((0, 1)),
                "TIME" => Some((0, 0)),
                "ALERT" | "LEN" => Some((1, 1)),
                // SPEC-30: 旧脚本的函数调用形式也要明确报不支持，并保留原始位置。
                "AMIIBO" => return Err(unsupported_amiibo(&ins.location)),
                "APPEND" | "BEEP" => Some((2, 2)),
                _ => builder
                    .program
                    .functions
                    .get(name)
                    .map(|f| (f.parameters.len(), f.parameters.len())),
            };
            let Some((min, max)) = arity else {
                return Err(ScriptError::new(
                    "SCRIPT_COMPILE",
                    format!("未知函数 {name}"),
                    &ins.location,
                ));
            };
            if !(min..=max).contains(argc) {
                return Err(ScriptError::new(
                    "SCRIPT_COMPILE",
                    format!("函数 {name} 需要 {min}..={max} 个参数，收到 {argc} 个"),
                    &ins.location,
                ));
            }
        }
    }
    let program = builder.program;
    // SPEC-24 / 实机审查 #7: 只拦截入口或导入库实际引用的坏标签，在发出任何按键前定位错误。
    for label in program.label_references() {
        if let Some(reason) = bundle.label_errors.get(label) {
            let reference = program
                .code
                .iter()
                .find(|ins| matches!(&ins.op, Op::Read(name) if name.strip_prefix('@') == Some(label)))
                .expect("静态标签引用来自读取指令");
            return Err(ScriptError::new(
                "SCRIPT_COMPILE",
                format!("图像标签「{label}」无法加载：{reason}"),
                &reference.location,
            ));
        }
    }
    Ok(program)
}

fn unsupported_amiibo(location: &ScriptLocation) -> ScriptError {
    ScriptError::new("SCRIPT_COMPILE", "本软件不支持 Amiibo 功能", location)
}

struct Builder {
    program: ScriptProgram,
    phases: BTreeMap<Address, usize>,
    unresolved: Vec<(usize, bool)>,
}

#[derive(Clone, Copy)]
struct Line<'a> {
    text: &'a str,
    number: u32,
}

struct LoopScope {
    owner: Option<Address>,
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

struct Unit<'a, 'b> {
    lines: Vec<Line<'a>>,
    file: &'a str,
    cursor: usize,
    builder: &'b mut Builder,
    loops: Vec<LoopScope>,
    locals: Vec<BTreeSet<String>>,
    in_function: bool,
    available: &'b BTreeSet<String>,
    depth: usize,
}

const CLOSERS: &[&str] = &[
    "ELIF", "ELSE", "ENDIF", "NEXT", "END", "ENDWHILE", "ENDFUNC",
];

fn head(text: &str) -> (String, &str) {
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (name.to_ascii_uppercase(), rest.trim())
}

fn child(parent: &[usize], index: usize) -> Address {
    parent.iter().copied().chain([index]).collect()
}

pub(crate) fn button_key(key: &str) -> Option<&str> {
    match key {
        "LS" => Some("LCLICK"),
        "RS" => Some("RCLICK"),
        "A" | "B" | "X" | "Y" | "L" | "R" | "ZL" | "ZR" | "PLUS" | "MINUS" | "HOME" | "CAPTURE"
        | "LCLICK" | "RCLICK" | "UP" | "DOWN" | "LEFT" | "RIGHT" | "UPLEFT" | "UPRIGHT"
        | "DOWNLEFT" | "DOWNRIGHT" => Some(key),
        _ => None,
    }
}

impl Unit<'_, '_> {
    fn loc(&self, line: u32) -> ScriptLocation {
        ScriptLocation {
            file: self.file.into(),
            line,
        }
    }
    fn err(&self, loc: &ScriptLocation, msg: impl Into<String>) -> ScriptError {
        ScriptError::new("SCRIPT_COMPILE", msg, loc)
    }
    fn emit(&mut self, addr: &Address, loc: &ScriptLocation, op: Op) -> usize {
        let pc = self.builder.program.code.len();
        // SPEC-30：形参、分支和 FOR 声明仅在本块内有效。WHILE 里的赋值沿用外层作用域。
        if !self.available.is_empty() {
            match &op {
                Op::Set(name) if single_dollar(name) => {
                    if let Some(scope) = self.locals.last_mut() {
                        scope.insert(name.clone());
                    } else {
                        let key = self.builder.program.variable_key(addr, name.clone());
                        self.builder.program.import_globals.insert(key);
                    }
                }
                Op::Read(name)
                    if single_dollar(name)
                        && !self.locals.iter().any(|scope| scope.contains(name))
                        && !self
                            .builder
                            .program
                            .import_globals
                            .contains(&self.builder.program.variable_key(addr, name.clone())) =>
                {
                    self.builder.unresolved.push((pc, self.in_function));
                }
                _ => {}
            }
        }
        let phase = self.builder.phases.entry(addr.clone()).or_default();
        self.builder.program.code.push(Instruction {
            op,
            address: addr.clone(),
            phase: *phase,
            location: loc.clone(),
        });
        self.builder
            .program
            .positions
            .insert((addr.clone(), *phase), pc);
        *phase += 1;
        pc
    }
    fn patch(&mut self, pc: usize, target: usize) {
        match &mut self.builder.program.code[pc].op {
            Op::Branch { target: dest, .. }
            | Op::LoopTest { target: dest, .. }
            | Op::Jump(dest) => *dest = target,
            _ => unreachable!(),
        }
    }
    fn signature(&mut self, addr: &Address, text: &str) {
        self.builder
            .program
            .signatures
            .insert(addr.clone(), text.to_owned());
    }
    fn current(&self) -> Option<Line<'_>> {
        self.lines.get(self.cursor).copied()
    }
    fn consume(&mut self, words: &[&str], opening: &ScriptLocation) -> Result<(), ScriptError> {
        let Some(line) = self.current() else {
            return Err(self.err(opening, format!("缺少 {}", words.join(" 或 "))));
        };
        let (key, rest) = head(line.text);
        if !words.contains(&key.as_str()) || !rest.is_empty() {
            return Err(self.err(
                &self.loc(line.number),
                format!("需要 {}", words.join(" 或 ")),
            ));
        }
        self.cursor += 1;
        Ok(())
    }
    fn lower(&mut self, addr: &Address, loc: &ScriptLocation, expr: Expr) {
        let op = match expr {
            Expr::Value(v) => Op::Push(v),
            Expr::Read(name) => {
                if let Some(label) = name.strip_prefix('@') {
                    self.builder.program.labels.insert(label.into());
                }
                Op::Read(name)
            }
            Expr::Unary(op, value) => {
                self.lower(addr, loc, *value);
                Op::Unary(op)
            }
            Expr::Binary(op, left, right) => {
                self.lower(addr, loc, *left);
                if matches!(op.as_str(), "and" | "or") {
                    let truth = op == "or";
                    let branch = self.emit(addr, loc, Op::Branch { truth, target: 0 });
                    self.lower(addr, loc, *right);
                    self.emit(addr, loc, Op::Bool);
                    let jump = self.emit(addr, loc, Op::Jump(0));
                    let skip = self.emit(addr, loc, Op::Push(Value::Bool(truth)));
                    self.patch(branch, skip);
                    let end = self.emit(addr, loc, Op::Mark);
                    self.patch(jump, end);
                    return;
                }
                self.lower(addr, loc, *right);
                Op::Binary(op)
            }
            Expr::Call(name, values) => {
                let n = values.len();
                for value in values {
                    self.lower(addr, loc, value);
                }
                Op::Call(name, n)
            }
            Expr::Array(values) => {
                let n = values.len();
                for value in values {
                    self.lower(addr, loc, value);
                }
                Op::Array(n)
            }
            Expr::Index(value, index) => {
                self.lower(addr, loc, *value);
                self.lower(addr, loc, *index);
                Op::Index
            }
            Expr::Slice(value, start, end) => {
                self.lower(addr, loc, *value);
                for boundary in [start, end] {
                    self.lower(addr, loc, boundary.map_or(Expr::Value(Value::Void), |e| *e));
                }
                Op::Slice
            }
        };
        self.emit(addr, loc, op);
    }
    fn expression(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        text: &str,
    ) -> Result<(), ScriptError> {
        self.lower(
            addr,
            loc,
            expr::parse(text).map_err(|msg| self.err(loc, msg))?,
        );
        Ok(())
    }
    fn block(&mut self, parent: &[usize], stoppers: &[&str]) -> Result<(), ScriptError> {
        self.depth += 1;
        let mut index = 0;
        let mut imports = self.depth == 1;
        while let Some(Line { text, number }) = self.lines.get(self.cursor).copied() {
            let (key, rest) = head(text);
            if stoppers.contains(&key.as_str()) {
                break;
            }
            let loc = self.loc(number);
            if self.depth > 128 {
                return Err(self.err(&loc, "语句嵌套过深"));
            }
            if CLOSERS.contains(&key.as_str()) {
                return Err(self.err(&loc, format!("意外的 {key}")));
            }
            let addr = child(parent, index);
            index += 1;
            self.cursor += 1;
            self.signature(&addr, text);
            match key.as_str() {
                "IMPORT" if imports => {
                    let path = import_path(text)
                        .map_err(|e| self.err(&loc, e.to_string()))?
                        .expect("已识别 IMPORT");
                    if !self.available.contains(&path.to_ascii_lowercase()) {
                        return Err(self.err(&loc, format!("脚本包缺少 {path}")));
                    }
                    self.emit(&addr, &loc, Op::Mark);
                }
                "IMPORT" => return Err(self.err(&loc, "IMPORT 只能位于脚本开头")),
                "IF" => self.conditional(&addr, &loc, rest)?,
                "FOR" | "WHILE" => self.loop_block(&addr, &loc, &key, rest)?,
                "FUNC" => self.function(&addr, &loc, rest, false)?,
                "EXTERN" => {
                    let (keyword, header) = head(rest);
                    if keyword != "FUNC" {
                        return Err(self.err(&loc, "EXTERN 后需要 FUNC 声明"));
                    }
                    self.function(&addr, &loc, header, true)?;
                }
                _ => self.simple(&addr, &loc, &key, rest, text)?,
            }
            imports &= key == "IMPORT";
        }
        self.depth -= 1;
        Ok(())
    }
    fn conditional(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        condition: &str,
    ) -> Result<(), ScriptError> {
        self.emit(addr, loc, Op::Mark);
        let mut jumps = Vec::new();
        let mut condition = condition.to_owned();
        let mut marker = loc.clone();
        let mut branch = 0;
        loop {
            let gate = child(addr, branch * 2);
            self.signature(&gate, &condition);
            self.emit(&gate, &marker, Op::Mark);
            self.expression(&gate, &marker, &condition)?;
            let missed = self.emit(
                &gate,
                &marker,
                Op::Branch {
                    truth: false,
                    target: 0,
                },
            );
            self.locals.push(BTreeSet::new());
            self.block(&child(addr, branch * 2 + 1), &["ELIF", "ELSE", "ENDIF"])?;
            self.locals.pop();
            jumps.push(self.emit(&gate, &marker, Op::Jump(0)));
            let remain = self.emit(&gate, &marker, Op::Mark);
            self.patch(missed, remain);
            let Some(line) = self.current() else {
                break;
            };
            let (key, rest) = head(line.text);
            let rest = rest.to_owned();
            marker = self.loc(line.number);
            match key.as_str() {
                "ELIF" => {
                    self.cursor += 1;
                    condition = rest;
                    branch += 1;
                }
                "ELSE" => {
                    self.consume(&["ELSE"], loc)?;
                    let gate = child(addr, branch * 2 + 2);
                    // 暂停在 ELSE 中时，不能把已选择的分支替换成同位置的 ELIF。
                    self.signature(&gate, "ELSE");
                    self.emit(&gate, &marker, Op::Mark);
                    self.locals.push(BTreeSet::new());
                    self.block(&child(addr, branch * 2 + 3), &["ENDIF"])?;
                    self.locals.pop();
                    break;
                }
                _ => break,
            }
        }
        self.consume(&["ENDIF"], loc)?;
        let end = self.emit(addr, loc, Op::Mark);
        for jump in jumps {
            self.patch(jump, end);
        }
        Ok(())
    }
    fn loop_block(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        key: &str,
        condition: &str,
    ) -> Result<(), ScriptError> {
        let is_for = key == "FOR";
        let counted = is_for && !condition.is_empty();
        let mut counters = BTreeSet::new();
        if counted {
            let variable = if let Some((var, (lower, upper, step))) = loop_range(condition) {
                for value in [lower, upper, step] {
                    self.expression(addr, loc, value)?;
                }
                counters.insert(var.to_owned());
                Some(var.to_owned())
            } else if loop_counter(condition).is_some() {
                return Err(self.err(loc, "FOR 范围缺少 TO"));
            } else {
                self.expression(addr, loc, condition)?;
                None
            };
            self.emit(addr, loc, Op::LoopInit(variable));
        }
        let check = self.emit(addr, loc, Op::Mark);
        let branch = if counted {
            Some(self.emit(
                addr,
                loc,
                Op::LoopTest {
                    owner: addr.clone(),
                    target: 0,
                },
            ))
        } else if !is_for {
            self.expression(addr, loc, condition)?;
            Some(self.emit(
                addr,
                loc,
                Op::Branch {
                    truth: false,
                    target: 0,
                },
            ))
        } else {
            None
        };
        self.loops.push(LoopScope {
            owner: counted.then(|| addr.clone()),
            breaks: Vec::new(),
            continues: Vec::new(),
        });
        let closers: &[_] = if is_for {
            &["NEXT"]
        } else {
            &["END", "ENDWHILE"]
        };
        if is_for {
            self.locals.push(counters);
        }
        self.block(&child(addr, 0), closers)?;
        if is_for {
            self.locals.pop();
        }
        self.consume(closers, loc)?;
        let scope = self.loops.pop().expect("有循环作用域");
        let next = self.emit(addr, loc, Op::Mark);
        if counted {
            self.emit(addr, loc, Op::LoopNext(addr.clone()));
        }
        self.emit(addr, loc, Op::Jump(check));
        let end = self.emit(addr, loc, Op::Mark);
        if counted {
            self.emit(addr, loc, Op::LoopDrop(addr.clone()));
        }
        if let Some(branch) = branch {
            self.patch(branch, end);
        }
        for pc in scope.breaks {
            self.patch(pc, end);
        }
        for pc in scope.continues {
            self.patch(pc, next);
        }
        Ok(())
    }
    fn function(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        header: &str,
        external: bool,
    ) -> Result<(), ScriptError> {
        if self.depth != 1 {
            return Err(self.err(loc, "FUNC 必须位于顶层"));
        }
        let split = header
            .find(|c: char| c == '(' || c == ':' || c.is_whitespace())
            .unwrap_or(header.len());
        let name = &header[..split];
        if !valid_function_name(name) {
            return Err(self.err(loc, "无效函数名"));
        }
        let mut tail = header[split..].trim();
        let mut parameters = Vec::new();
        if let Some(raw) = tail.strip_prefix('(') {
            let (args, rest) = raw
                .split_once(')')
                .ok_or_else(|| self.err(loc, "FUNC 参数缺少 )"))?;
            tail = rest.trim();
            if !args.trim().is_empty() {
                for arg in expr::split(args, ',') {
                    let (raw_name, ty) = arg.split_once(':').unwrap_or((arg, "INT"));
                    let param = raw_name.trim();
                    let ty = ty.trim().to_ascii_uppercase();
                    if !param.starts_with('$')
                        || !expr::variable(param)
                        || !valid_type(&ty, false)
                        || parameters.iter().any(|(old, _)| old == param)
                    {
                        return Err(self.err(loc, format!("无效或重复的参数 {arg}")));
                    }
                    parameters.push((param.to_owned(), ty));
                }
            }
        }
        let external_module = if external {
            // FROM 在参数列表和返回类型之后，路径按原文传给宿主绑定表。
            let (kind, module) = split_keyword(tail, "FROM")
                .ok_or_else(|| self.err(loc, "EXTERN FUNC 声明缺少 FROM"))?;
            tail = kind;
            if !tail.starts_with(':') {
                return Err(self.err(loc, "EXTERN FUNC 需要返回类型"));
            }
            match expr::parse(module) {
                Ok(Expr::Value(Value::Text(module))) if !module.is_empty() => Some(module),
                _ => return Err(self.err(loc, "FROM 需要非空字符串")),
            }
        } else {
            None
        };
        let returns = if tail.is_empty() {
            "VOID".into()
        } else {
            tail.strip_prefix(':')
                .ok_or_else(|| self.err(loc, "FUNC 声明格式无效"))?
                .trim()
                .to_ascii_uppercase()
        };
        if !valid_type(&returns, true) {
            return Err(self.err(loc, format!("未知返回类型 {returns}")));
        }
        let skip = (!external).then(|| self.emit(addr, loc, Op::Jump(0)));
        let entry = self.emit(addr, loc, Op::Mark);
        if self
            .builder
            .program
            .functions
            .insert(
                name.into(),
                Function {
                    entry,
                    parameters,
                    returns,
                    external_module,
                },
            )
            .is_some()
        {
            return Err(self.err(loc, format!("重复函数 {name}")));
        }
        let Some(skip) = skip else {
            return Ok(());
        };
        self.in_function = true;
        self.locals.push(
            self.builder.program.functions[name]
                .parameters
                .iter()
                .map(|(name, _)| name.clone())
                .collect(),
        );
        self.block(&child(addr, 0), &["ENDFUNC"])?;
        self.locals.pop();
        self.in_function = false;
        self.consume(&["ENDFUNC"], loc)?;
        self.emit(addr, loc, Op::Push(Value::Void));
        self.emit(addr, loc, Op::Return);
        let end = self.emit(addr, loc, Op::Mark);
        self.patch(skip, end);
        Ok(())
    }
    fn simple(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        key: &str,
        rest: &str,
        text: &str,
    ) -> Result<(), ScriptError> {
        if let Some((name, assign, value)) = assignment(text) {
            if assign != "=" {
                self.emit(addr, loc, Op::Read(name.to_owned()));
            }
            self.expression(addr, loc, value)?;
            if assign != "=" {
                self.emit(addr, loc, Op::Binary(assign.trim_end_matches('=').into()));
            }
            self.emit(addr, loc, Op::Set(name.into()));
            return Ok(());
        }
        if text.bytes().all(|c| c.is_ascii_digit()) {
            return self.wait(addr, loc, text);
        }
        match key {
            "WAIT" => return self.wait(addr, loc, rest),
            "RETURN" => {
                if !self.in_function {
                    return Err(self.err(loc, "RETURN 只能用于函数内"));
                }
                if rest.is_empty() {
                    self.emit(addr, loc, Op::Push(Value::Void));
                } else {
                    self.expression(addr, loc, rest)?;
                }
                self.emit(addr, loc, Op::Return);
            }
            "BREAK" | "CONTINUE" => {
                let level: usize = if rest.is_empty() {
                    1
                } else if key == "BREAK" {
                    rest.parse()
                        .map_err(|_| self.err(loc, "无效的 BREAK 层级"))?
                } else {
                    return Err(self.err(loc, "CONTINUE 不接受参数"));
                };
                if level == 0 || level > self.loops.len() || level > 3 {
                    return Err(self.err(loc, "跳转超出当前循环深度"));
                }
                let target = self.loops.len() - level;
                let abandoned: Vec<_> = self.loops[target + 1..]
                    .iter()
                    .filter_map(|l| l.owner.clone())
                    .collect();
                for owner in abandoned {
                    self.emit(addr, loc, Op::LoopDrop(owner));
                }
                let jump = self.emit(addr, loc, Op::Jump(0));
                let scope = &mut self.loops[target];
                if key == "BREAK" {
                    scope.breaks.push(jump);
                } else {
                    scope.continues.push(jump);
                }
            }
            "PRINT" | "ALERT" => {
                let parts = expr::split(rest, '&');
                for part in parts {
                    let value = if expr::variable(part) || part.starts_with(['\'', '"', '(']) {
                        expr::parse(part).map_err(|msg| self.err(loc, msg))?
                    } else {
                        Expr::Value(Value::Text(part.into()))
                    };
                    self.lower(addr, loc, value);
                }
                // 前置空串强制 PRINT 的 & 按文本拼接；变量为数字时也保留十进制表示。
                self.emit(addr, loc, Op::Concat(expr::split(rest, '&').len()));
                self.emit(
                    addr,
                    loc,
                    Op::Output {
                        alert: key == "ALERT",
                    },
                );
            }
            // SPEC-30: 旧指令已移除，直接报告不支持，避免旧脚本看似成功却丢失动作。
            "AMIIBO" => return Err(unsupported_amiibo(loc)),
            "LS" | "RS"
                if !rest.is_empty()
                    && !rest.eq_ignore_ascii_case("UP RELEASE")
                    && !rest.eq_ignore_ascii_case("PRESS") =>
            {
                let button_mode = rest.eq_ignore_ascii_case("CLICK");
                if button_mode {
                    self.button(addr, loc, key, "")?;
                } else {
                    self.stick(addr, loc, key, rest)?;
                }
            }
            // SPEC-29/30：录制和原版均把 UP DOWN 读作按下向上、DOWN UP 读作松开向下。
            // 只有第二个词不可能是动作时，才兼容 DOWN A、UP LEFT 等前缀写法。
            "DOWN" | "UP"
                if let Some(button) = button_key(&rest.to_ascii_uppercase())
                    && !matches!(button, "DOWN" | "UP") =>
            {
                self.button(addr, loc, button, key)?
            }
            key if button_key(key).is_some() => self.button(addr, loc, key, rest)?,
            _ => {
                let call = if key == "CALL" { rest } else { text };
                let end = call
                    .find(|c: char| c == '(' || c.is_whitespace())
                    .unwrap_or(call.len());
                let name = &call[..end];
                if !valid_function_name(name) {
                    return Err(self.err(loc, format!("未知语句 {text}")));
                }
                let tail = call[end..].trim();
                if tail.starts_with('(') {
                    self.expression(addr, loc, call)?;
                } else {
                    let args = if tail.is_empty() {
                        Vec::new()
                    } else {
                        expr::split(tail, ',')
                    };
                    let argc = args.len();
                    for arg in args {
                        self.expression(addr, loc, arg)?;
                    }
                    self.emit(addr, loc, Op::Call(name.into(), argc));
                }
                self.emit(addr, loc, Op::Pop);
            }
        }
        Ok(())
    }
    fn wait(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        rest: &str,
    ) -> Result<(), ScriptError> {
        self.expression(addr, loc, if rest.is_empty() { "50" } else { rest })?;
        self.emit(addr, loc, Op::Wait);
        Ok(())
    }
    fn button(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        key: &str,
        rest: &str,
    ) -> Result<(), ScriptError> {
        let key = button_key(key).expect("按键已验证").to_owned();
        let mode = rest.to_ascii_uppercase();
        if matches!(mode.as_str(), "DOWN" | "UP" | "PRESS" | "UP RELEASE") {
            self.emit(
                addr,
                loc,
                Op::Button {
                    key,
                    pressed: matches!(mode.as_str(), "DOWN" | "PRESS"),
                    timed: false,
                },
            );
        } else {
            self.expression(addr, loc, if rest.is_empty() { "50" } else { rest })?;
            self.emit(
                addr,
                loc,
                Op::Button {
                    key,
                    pressed: true,
                    timed: true,
                },
            );
        }
        Ok(())
    }
    fn stick(
        &mut self,
        addr: &Address,
        loc: &ScriptLocation,
        key: &str,
        rest: &str,
    ) -> Result<(), ScriptError> {
        let side = if key == "LS" {
            StickSide::Left
        } else {
            StickSide::Right
        };
        let fields = expr::split(rest, ',');
        let direction = fields[0].to_ascii_uppercase();
        let named = match direction.as_str() {
            "RIGHT" => Some(0),
            "UPRIGHT" => Some(45),
            "UP" => Some(90),
            "UPLEFT" => Some(135),
            "LEFT" => Some(180),
            "DOWNLEFT" => Some(225),
            "DOWN" => Some(270),
            "DOWNRIGHT" => Some(315),
            "RESET" => Some(-1),
            _ => None,
        };
        let coordinates = fields[0]
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .map(|s| expr::split(s, ','))
            .filter(|xy| xy.len() == 2);
        let (polar, duration) = if let Some(xy) = coordinates {
            if fields.len() > 2 {
                return Err(self.err(loc, "摇杆坐标参数过多"));
            }
            for item in xy {
                self.expression(addr, loc, item)?;
            }
            (false, fields.get(1).copied())
        } else if named.is_none() && fields.len() == 3 {
            self.expression(addr, loc, fields[0])?;
            self.expression(addr, loc, fields[1])?;
            (false, Some(fields[2]))
        } else {
            if fields.len() > 2 || (direction == "RESET" && fields.len() > 1) {
                return Err(self.err(loc, "摇杆参数无效"));
            }
            if let Some(degrees) = named {
                self.emit(addr, loc, Op::Push(Value::Int(degrees)));
            } else {
                self.expression(addr, loc, fields[0])?;
            }
            (true, fields.get(1).copied())
        };
        if let Some(duration) = duration {
            self.expression(addr, loc, duration)?;
        }
        self.emit(
            addr,
            loc,
            Op::Stick {
                side,
                polar,
                timed: duration.is_some(),
            },
        );
        Ok(())
    }
}

fn assignment(text: &str) -> Option<(&str, &str, &str)> {
    let end = text.find(|c: char| !expr::name_char(c) && c != '$')?;
    let name = &text[..end];
    if !name.starts_with(['$', '_']) || !expr::variable(name) {
        return None;
    }
    let rest = text[end..].trim_start();
    let op = [
        "<<=", ">>=", "+=", "-=", "*=", "/=", "\\=", "%=", "&=", "|=", "^=", "=",
    ]
    .into_iter()
    .find(|op| rest.starts_with(op))?;
    Some((name, op, rest[op.len()..].trim()))
}

// SPEC-05：比较分界和每轮增量只认带符号的整数字面量，不能把未知变量当作零。
fn integer_literal(value: Expr) -> Option<i64> {
    match value {
        Expr::Value(Value::Int(n)) => Some(i64::from(n)),
        Expr::Unary(sign, v) if matches!(sign.as_str(), "-" | "+") => {
            let Expr::Value(n) = *v else { return None };
            Some(i64::from(expr::unary(&sign, n).ok()?.int().ok()?))
        }
        _ => None,
    }
}

// SPEC-05：同一变量的直接增减与展开赋值等价；其它表达式不按等差更新推断。
fn loop_increment(text: &str) -> Option<i64> {
    let (key, op, rhs) = assignment(text)?;
    let delta = match (op, expr::parse(rhs).ok()?) {
        ("+=", value) => integer_literal(value)?,
        ("-=", value) => -integer_literal(value)?,
        ("=", Expr::Binary(op, left, right)) => match (*left, *right) {
            (Expr::Read(name), value) if name == key && op == "-" => -integer_literal(value)?,
            (Expr::Read(name), value) | (value, Expr::Read(name)) if name == key && op == "+" => {
                integer_literal(value)?
            }
            _ => return None,
        },
        _ => return None,
    };
    (delta != 0).then_some(delta)
}

// SPEC-05：预检与编译共用范围语法，保留缺 TO 时的原行错误。
fn loop_counter(condition: &str) -> Option<(&str, &str)> {
    let (var, range) = condition.split_once('=')?;
    let var = var.trim();
    (var.starts_with('$') && expr::variable(var)).then_some((var, range))
}

fn loop_range(condition: &str) -> Option<(&str, (&str, &str, &str))> {
    let (var, range) = loop_counter(condition)?;
    let (lower, upper) = split_keyword(range, "TO")?;
    let (upper, step) = split_keyword(upper, "STEP").unwrap_or((upper, "1"));
    Some((var, (lower, upper, step)))
}

fn split_keyword<'a>(text: &'a str, keyword: &str) -> Option<(&'a str, &'a str)> {
    let mut offset = 0;
    for part in text.split_inclusive(char::is_whitespace) {
        if part.trim().eq_ignore_ascii_case(keyword) {
            return Some((text[..offset].trim(), text[offset + part.len()..].trim()));
        }
        offset += part.len();
    }
    None
}

fn valid_function_name(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_alphabetic) && name.chars().all(expr::name_char)
}

fn valid_type(name: &str, allow_void: bool) -> bool {
    matches!(
        name.strip_suffix("[]").unwrap_or(name),
        "INT" | "DOUBLE" | "BOOL" | "STRING" | "PTR"
    ) || (allow_void && name == "VOID")
}

#[test]
fn integer_preflight_checks_known_indices_after_concatenation() {
    // SPEC-05/09：最小反例是 $a=[1]、$b=$a+$a、_目标帧数=$b[2]。缓存中间结果不能改变边界。
    for n in 1..=3 {
        let values = vec!["1"; n].join(",");
        for (setup, array) in [
            ("$b=$a+$a", "$b"),
            ("$c=$a\n$b=$a+$c", "$b"),
            ("$a+=$a", "$a"),
            ("", "($a+$a)"),
        ] {
            let len = 2 * n as i32;
            for i in -1..=len + 1 {
                let text = format!("$a=[{values}]\n{setup}\n_目标帧数={array}[{i}]");
                let program = compile_text("入口.ecs", &text).unwrap();
                assert_eq!(
                    program.integer_initializer("_目标帧数").is_some(),
                    (0..len).contains(&i),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn integer_preflight_keeps_lengths_and_selected_values_without_guessing_dynamic_data() {
    // SPEC-05：数组拼接允许两侧类型不同。只校验选中位置，切片和 LEN 使用真实长度，未知量不当零。
    for (body, valid) in [
        ("$a=[1]\n$b=['错']\n$c=$a+$b\n_目标帧数=$c[1]", false),
        ("$a=['错']\n$b=[1]\n$c=$a+$b\n_目标帧数=$c[1]", true),
        ("$a=[0]\n$b=$a+$a\n_目标帧数=1/$b[1]", false),
        ("$a=[1]\n$b=$a+$a\n_目标帧数=1/(LEN($b)-2)", false),
        ("$a=[1]\n$b=$a+$a\n_目标帧数=$b[LEN($b)-1]", true),
        ("$a=[1]\n$b=$a+$a\n_目标帧数=LEN($b[0:3])", false),
        ("$a=[1]\n$b=$a+$a\n_目标帧数=LEN($b[2:1])", false),
        ("$a=[1,0]\n$b=$a+$a\n_目标帧数=1/$b[1:3][0]", false),
        ("$a=[1,0]\n$b=$a+$a\n_目标帧数=1/$b[1:3][1]", true),
        ("$a=[1]\n$b=[2]\n$c=[$a,$b]\n_目标帧数=$c[2][0]", false),
        ("$a=[1]\n$b=$a+$a\n_目标帧数=APPEND($b,0)[3]", false),
        ("$a='甲'\n$b=$a+$a\n_目标帧数=1/(LEN($b)-2)", false),
        ("$a='甲'\n$b=$a+$a\n_目标帧数=LEN($b[1:2])", true),
        ("$a='甲'\n$b=$a+$a\n_目标帧数=LEN($b[2])", false),
        ("_目标帧数=[RAND(10)][1]", false),
        ("_目标帧数=[RAND(10)][0]", true),
        ("_目标帧数=1/[0,1][RAND(2)]", true),
        ("_目标帧数=1/[0,@画面][1]", true),
        ("_目标帧数=LEN([1,2][RAND(2):])", true),
        ("_目标帧数=APPEND([][:RAND(1)],3)[0]", true),
        // 直接使用的已知常量沿用运行时比较与文本格式，不能因拼接的内存保护丢掉值。
        ("_目标帧数=1/(LEN('' & [1])-3)", false),
        ("_目标帧数=LEN('' & ([1]==[1]))", true),
        ("_目标帧数=LEN('' & ('a'+'b'=='ab'))", true),
    ] {
        let program = compile_text("入口.ecs", body).unwrap();
        assert_eq!(
            program.integer_initializer("_目标帧数").is_some(),
            valid,
            "{body}"
        );
    }
}

#[test]
fn integer_preflight_does_not_materialize_concatenations() {
    // SPEC-05：仅用八次自拼接，验证预检不会真的展开集合作为初值。没有任何设备或大内存请求。
    for literal in ["'a'", "[1]"] {
        let script = format!(
            "$值 = {literal}\n{}_目标帧数 = LEN($值)",
            "$值 = $值 + $值\n".repeat(8)
        );
        let program = compile_text("入口.ecs", &script).unwrap();
        assert_eq!(program.integer_initializer("_目标帧数"), Some("LEN($值)"));
        let mut vars = BTreeMap::new();
        let key = program.variable_key(&[0], "$值");
        for source in std::iter::once(literal).chain(std::iter::repeat_n("$值 + $值", 8)) {
            let value = program
                .initial_value(
                    expr::parse(source).unwrap(),
                    &vars,
                    source == literal,
                    &[0],
                    None,
                )
                .unwrap();
            vars.insert(key, value);
        }
        assert!(
            matches!(
                vars[&key],
                Initial::Text(Some(256)) | Initial::Array(Some(256), _)
            ),
            "{literal}"
        );
        // 每次拼接只增加一个节点，不能把前一层内容复制两次。
        if let Initial::Array(_, data) = &vars[&key] {
            let Elements::Join(128, Initial::Array(_, left), Initial::Array(_, right)) =
                data.as_ref()
            else {
                panic!("应保留数组拼接关系")
            };
            assert!(Rc::ptr_eq(left, right));
        }
    }
}

#[test]
fn spec05_entry_replacements_keep_addresses_labels_and_source_lines() {
    // SPEC-05/09/31：右值可以生成多条指令和短路跳转。只在原位填充，避免影响其它语句、
    // 入口赋值复核、导入库，以及按物理行报告的错误。
    let mut bundle = ScriptBundle::standalone(
        "入口.ecs",
        "IMPORT '库.ecs'\n_目标帧数 = 1 + @画面\nIF _目标帧数\n$开关 = 0 OR 检查()\n\
         $开关 += 1\nENDIF\nFUNC 检查: INT\nRETURN 1\nENDFUNC",
    );
    bundle.libraries.push((
        "lib/库.ecs".into(),
        ScriptBundle::standalone("库.ecs", "$开关 = 1 + @库标签").main,
    ));
    let frozen = compile_bundle(&bundle).unwrap();
    for value in [i32::MIN, 0, 37, i32::MAX] {
        let mut copy = frozen.clone();
        copy.replace_entry_integer("_目标帧数", value);
        copy.replace_entry_integer("$开关", value);
        assert_eq!(copy.code.len(), frozen.code.len());
        assert_eq!(copy.signatures, frozen.signatures);
        assert_eq!(copy.positions, frozen.positions);
        assert_eq!(copy.units, frozen.units);
        assert_eq!(copy.label_references(), frozen.label_references());
        assert_eq!(copy.functions["检查"].entry, frozen.functions["检查"].entry);
        for (before, after) in frozen.code.iter().zip(&copy.code) {
            assert_eq!(after.address, before.address);
            assert_eq!(after.phase, before.phase);
            assert_eq!(after.location, before.location);
            if before.location.file != "入口.ecs"
                || !matches!(before.location.line, 2 | 4)
                || matches!(before.op, Op::Set(_))
            {
                assert_eq!(after.op, before.op);
            } else if before.phase == 0 {
                assert_eq!(after.op, Op::Push(Value::Int(value)));
            } else {
                assert_eq!(after.op, Op::Mark);
            }
        }
    }
}
