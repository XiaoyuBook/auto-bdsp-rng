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
    /// 栈上依次为 `depth` 个下标、新值和数组（下标与新值先求值，数组最后读取），
    /// 替换元素后压回整个数组；复合赋值携带运算符。
    SetIndex {
        depth: usize,
        op: Option<String>,
    },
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

    // SPEC-05/09：WHILE 的回边在条件前，退出那次也会调用函数。FOR 的计数表达式在回边外。
    fn while_test(&self, site: &Instruction) -> Option<&str> {
        let (kind, test) = head(self.signatures.get(&site.address)?);
        (site.address.len().is_multiple_of(2) && kind == "WHILE").then_some(test)
    }

    // SPEC-05/30：函数可能改写 $$ 或定义方的根变量，调用前复制的下标随之失效。
    // 沿确定的前向跳转排除未执行的写入，间接调用按定义去重，单 $ 形参只改调用帧。
    fn may_write_variables(&self, name: &str) -> bool {
        let mut pending = vec![(name, true)];
        let mut seen = BTreeSet::new();
        while let Some((callee, mut direct)) = pending.pop() {
            let Some(function) = self.functions.get(callee) else {
                continue;
            };
            if !seen.insert(callee) {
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
                    Op::Call(other, _) => {
                        // WHILE 条件可能在不同轮次进入不同分支，保守检查间接调用中的写入。
                        pending.push((other.as_str(), direct && self.while_test(ins).is_none()))
                    }
                    Op::Set(key) => {
                        if single_dollar(key) && function.parameters.iter().any(|(p, _)| p == key) {
                            continue;
                        }
                        return true;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    // SPEC-05：沿用 ECS 表达式树和运行时的纯运算。动态整数只检查类型，不伪造时间或标签分值。
    fn initial_value(
        &self,
        expr: Expr,
        vars: &BTreeMap<(bool, &str), Initial>,
        materialize: bool,
        address: &[usize],
    ) -> Option<Initial> {
        use Initial::{Array, DynamicBool, DynamicDouble, DynamicInt, Known, Text};
        let evaluate = |e| self.initial_value(e, vars, materialize, address);
        Some(match expr {
            Expr::Value(v) => Known(v),
            Expr::Read(key) if key.starts_with('@') || key.eq_ignore_ascii_case("$$TIME") => {
                DynamicInt
            }
            Expr::Read(key) => {
                let binding = self.variable_key(address, key.as_str());
                vars.get(&binding).cloned().unwrap_or(Known(Value::Int(0)))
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
                    // FR-24：宿主文字识别不能当成脚本函数查找，坐标须为整数，结果只知是文本。
                    "OCR" => {
                        for arg in args.by_ref().take(4) {
                            if !evaluate(arg)?.integer() {
                                return None;
                            }
                        }
                        evaluate(args.next()?)?;
                        Text(None)
                    }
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
            // FR-24：成员判断只对文本子串和数组成立，结果是布尔，不能落入整数运算。
            (a, b) if op == "in" => (a.text() && b.text()
                || matches!(b, Self::Array(..) | Self::Known(Value::Array(_))))
            .then_some(Self::DynamicBool),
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
                "OCR" => Some((5, 5)),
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
    /// 按后序发出指令。用显式工作栈代替递归，深表达式不会占用调用栈（FR-25）。
    fn lower(&mut self, addr: &Address, loc: &ScriptLocation, expr: Expr) {
        enum Task {
            Lower(Expr),
            Emit(Op),
            // 短路右侧之前：发出待回填的分支。
            ShortStart(bool),
            // 短路右侧之后：转布尔、跳过常量并回填两处跳转。
            ShortEnd(bool),
        }
        let mut tasks = vec![Task::Lower(expr)];
        let mut branches = Vec::new();
        while let Some(task) = tasks.pop() {
            let expr = match task {
                Task::Lower(expr) => expr,
                Task::Emit(op) => {
                    self.emit(addr, loc, op);
                    continue;
                }
                Task::ShortStart(truth) => {
                    branches.push(self.emit(addr, loc, Op::Branch { truth, target: 0 }));
                    continue;
                }
                Task::ShortEnd(truth) => {
                    let branch = branches.pop().expect("短路分支成对出现");
                    self.emit(addr, loc, Op::Bool);
                    let jump = self.emit(addr, loc, Op::Jump(0));
                    let skip = self.emit(addr, loc, Op::Push(Value::Bool(truth)));
                    self.patch(branch, skip);
                    let end = self.emit(addr, loc, Op::Mark);
                    self.patch(jump, end);
                    continue;
                }
            };
            // 子任务逆序压栈，弹出时即为源码求值顺序。
            match expr {
                Expr::Value(v) => tasks.push(Task::Emit(Op::Push(v))),
                Expr::Read(name) => {
                    if let Some(label) = name.strip_prefix('@') {
                        self.builder.program.labels.insert(label.into());
                    }
                    tasks.push(Task::Emit(Op::Read(name)));
                }
                Expr::Unary(op, value) => {
                    tasks.push(Task::Emit(Op::Unary(op)));
                    tasks.push(Task::Lower(*value));
                }
                Expr::Binary(op, left, right) if matches!(op.as_str(), "and" | "or") => {
                    let truth = op == "or";
                    tasks.push(Task::ShortEnd(truth));
                    tasks.push(Task::Lower(*right));
                    tasks.push(Task::ShortStart(truth));
                    tasks.push(Task::Lower(*left));
                }
                Expr::Binary(op, left, right) => {
                    tasks.push(Task::Emit(Op::Binary(op)));
                    tasks.push(Task::Lower(*right));
                    tasks.push(Task::Lower(*left));
                }
                Expr::Call(name, values) => {
                    tasks.push(Task::Emit(Op::Call(name, values.len())));
                    tasks.extend(values.into_iter().rev().map(Task::Lower));
                }
                Expr::Array(values) => {
                    tasks.push(Task::Emit(Op::Array(values.len())));
                    tasks.extend(values.into_iter().rev().map(Task::Lower));
                }
                Expr::Index(value, index) => {
                    tasks.push(Task::Emit(Op::Index));
                    tasks.push(Task::Lower(*index));
                    tasks.push(Task::Lower(*value));
                }
                Expr::Slice(value, start, end) => {
                    tasks.push(Task::Emit(Op::Slice));
                    for boundary in [end, start] {
                        tasks.push(Task::Lower(
                            boundary.map_or(Expr::Value(Value::Void), |e| *e),
                        ));
                    }
                    tasks.push(Task::Lower(*value));
                }
            }
        }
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
        // 与内建函数或表达式关键字同名的函数永远调不到（调用先落到内建或运算符），定义时就拒绝（FR-43）。
        if RESERVED_FUNCTION_NAMES
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(name))
        {
            return Err(self.err(loc, format!("函数名 {name} 与内建函数或关键字同名")));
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
        if let Some((name, indices, assign, value)) = indexed_assignment(text) {
            for index in &indices {
                self.expression(addr, loc, index)?;
            }
            self.expression(addr, loc, value)?;
            // FR-32：下标与右值可能调用函数改写同一数组，求值完成后才读取当前数组。
            self.emit(addr, loc, Op::Read(name.to_owned()));
            let op = (assign != "=").then(|| assign.trim_end_matches('=').to_owned());
            self.emit(
                addr,
                loc,
                Op::SetIndex {
                    depth: indices.len(),
                    op,
                },
            );
            self.emit(addr, loc, Op::Set(name.into()));
            return Ok(());
        }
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
                    // 函数外的 RETURN 结束整个脚本（新版伊机控脚本用它提前退出）。
                    if !rest.is_empty() {
                        return Err(self.err(loc, "函数外的 RETURN 不能带返回值"));
                    }
                    self.emit(addr, loc, Op::Halt);
                    return Ok(());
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
                for part in &parts {
                    // FR-31：引号或括号开头的片段先按表达式求值（如 "hi "+$s、"ab"[0]），
                    // 只有字符串未闭合时按原文输出，与伊机控一致。
                    let value = if expr::variable(part) || part.starts_with(['\'', '"', '(']) {
                        match expr::parse(part) {
                            Ok(value) => value,
                            Err(msg) if msg == expr::UNTERMINATED => {
                                Expr::Value(Value::Text((*part).into()))
                            }
                            Err(msg) => return Err(self.err(loc, msg)),
                        }
                    } else {
                        Expr::Value(Value::Text((*part).into()))
                    };
                    self.lower(addr, loc, value);
                }
                // 前置空串强制 PRINT 的 & 按文本拼接；变量为数字时也保留十进制表示。
                self.emit(addr, loc, Op::Concat(parts.len()));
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

const ASSIGN_OPS: [&str; 12] = [
    "<<=", ">>=", "+=", "-=", "*=", "/=", "\\=", "%=", "&=", "|=", "^=", "=",
];

/// `$数组[下标]... 运算符= 值`：返回变量名、各级下标原文、运算符和右值。
fn indexed_assignment(text: &str) -> Option<(&str, Vec<&str>, &str, &str)> {
    let end = text.find(|c: char| !expr::name_char(c) && c != '$')?;
    let name = &text[..end];
    if !name.starts_with(['$', '_']) || !expr::variable(name) {
        return None;
    }
    let mut rest = text[end..].trim_start();
    let mut indices = Vec::new();
    while let Some(inner) = rest.strip_prefix('[') {
        let mut depth = 1usize;
        let mut quote: Option<char> = None;
        let mut escape = false;
        let mut close = None;
        for (i, ch) in inner.char_indices() {
            // 引号内的 `\]`、`\"` 等转义与表达式解析一致，不当作下标结束或引号结束。
            if escape {
                escape = false;
                continue;
            }
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) if ch == '\\' => escape = true,
                Some(_) => {}
                None if matches!(ch, '\'' | '"') => quote = Some(ch),
                None if ch == '[' => depth += 1,
                None if ch == ']' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                None => {}
            }
        }
        let close = close?;
        indices.push(inner[..close].trim());
        rest = inner[close + 1..].trim_start();
    }
    if indices.is_empty() {
        return None;
    }
    let op = ASSIGN_OPS.into_iter().find(|op| rest.starts_with(op))?;
    if op == "=" && rest.starts_with("==") {
        return None;
    }
    Some((name, indices, op, rest[op.len()..].trim()))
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

// SPEC-05：计数器的比较分界只认带符号的整数字面量，不能把未知变量当作零。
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

// SPEC-05：先识别计数器，缺 TO 时由循环编译器在原行报错。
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

/// 调用时优先于用户函数解析的名字：内建函数与表达式里的关键字。
const RESERVED_FUNCTION_NAMES: &[&str] = &[
    "WAIT", "PRINT", "RAND", "TIME", "ALERT", "LEN", "AMIIBO", "APPEND", "BEEP", "OCR", "IN",
    "AND", "OR", "NOT", "TRUE", "FALSE",
];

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
fn spec05_index_expressions_are_never_fixed_integers() {
    // SPEC-05/09：$a=[1]、$b=$a+$a、_目标帧数=$b[2] 和下标有效的写法都属于表达式。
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
                let write = program.assignments("_目标帧数").next().unwrap();
                assert_eq!(write.fixed_integer(), None, "{text}");
            }
        }
    }
}

#[test]
fn expressions_keep_lengths_and_selected_values_without_guessing_dynamic_data() {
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
        let write = program.assignments("_目标帧数").next().unwrap();
        assert_eq!(write.fixed_integer(), None, "{body}");
        // 只检查普通表达式的运算结果。局部数组采用共享节点，下标和切片应保留成员类型。
        let mut vars = BTreeMap::new();
        for line in body.lines().take_while(|line| line.starts_with('$')) {
            let (name, _, rhs) = assignment(line).unwrap();
            let value = program
                .initial_value(expr::parse(rhs).unwrap(), &vars, false, &[0])
                .unwrap();
            vars.insert(program.variable_key(&[0], name), value);
        }
        let result = program.initial_value(expr::parse(write.rhs).unwrap(), &vars, true, &[0]);
        assert_eq!(result.is_some_and(|v| v.integer()), valid, "{body}");
    }
}

#[test]
fn expression_checks_share_concatenated_arrays_and_text_lengths() {
    // SPEC-05：八次自拼接只需保留长度与共享节点，避免类型检查实际展开集合。
    for literal in ["'a'", "[1]"] {
        let script = format!(
            "$值 = {literal}\n{}_目标帧数 = LEN($值)",
            "$值 = $值 + $值\n".repeat(8)
        );
        let program = compile_text("入口.ecs", &script).unwrap();
        let mut vars = BTreeMap::new();
        let key = program.variable_key(&[0], "$值");
        for source in std::iter::once(literal).chain(std::iter::repeat_n("$值 + $值", 8)) {
            let value = program
                .initial_value(expr::parse(source).unwrap(), &vars, source == literal, &[0])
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
