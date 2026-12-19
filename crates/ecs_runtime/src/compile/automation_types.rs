//! SPEC-05/09：自动任务在测种前冻结脚本。这里只检查编译时已有的类型，
//! 不执行指令、读取设备或按玩家的循环次数展开，编辑器仍可保存和检查未完成的脚本。

use super::{
    Elements, Expr, Function, Initial, Op, ScriptError, ScriptProgram, Value, assignment, expr,
    head, integer_literal,
};
use Initial::{Array, DynamicBool, DynamicDouble, DynamicInt, Known, Text};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

// SPEC-05：None 表示此处没有静态类型证据。与计数器表达式复用 Initial 的数组、拼接和切片，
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
    // SPEC-05：保留纯常量比较结果。收到设备读数或待注入参数时只能判断类型。
    if matches!(op, "==" | "!=" | "<" | "<=" | ">" | ">=" | "in")
        && let (Some(Known(x)), Some(Known(y))) = (&a, &b)
        && let Ok(v) = expr::binary(op, x.clone(), y.clone())
    {
        return Ok(Some(Known(v)));
    }
    Ok(Some(match op {
        "==" | "!=" => DynamicBool,
        // FR-24：成员判断只接受文本子串或数组成员，结果恒为布尔，不能当作整数时长。
        "in" if matches!(right, "ARRAY" | UNKNOWN)
            || right == "STRING" && matches!(left, "STRING" | UNKNOWN) =>
        {
            DynamicBool
        }
        "in" => return Err(format!("IN 需要字符串或数组，实际为 {left} 和 {right}")),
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

type Key<'a> = (bool, &'a str);
type Symbol<'a> = (&'a [usize], Key<'a>);

// SPEC-05/30：不同分支与返回路径只能合并共同类型。数组签名不转换元素，不能拿
// BOOL[] 拒绝真正返回整数的表，也不能把第一条返回路径的整数套到其它分支。
fn common_type(left: &Operand, right: &Operand) -> Operand {
    if !left.as_ref()?.same_type(right.as_ref()?) {
        return None;
    }
    if let (Some(Known(a)), Some(Known(b))) = (left, right)
        && a == b
    {
        return left.clone();
    }
    if kind(left) == "ARRAY" {
        let common = left.as_ref().and_then(common_element).filter(|a| {
            right
                .as_ref()
                .and_then(common_element)
                .is_some_and(|b| a.same_type(&b))
        });
        Some(Array(None, Rc::new(Elements::Dynamic(common))))
    } else {
        Some(declared(kind(left)))
    }
}

// SPEC-05：已知计数器参与计算动作下标时，按拼接段与步长求交。不按玩家写的
// 循环次数试跑，也不把仅在被跳过的下标上出现的布尔值认作一次真实按键。
#[derive(Clone, Copy)]
struct IndexRange {
    low: i64,
    high: i64,
    step: i64,
}

impl IndexRange {
    // SPEC-05：页码常从 1 开始，数组从 0 开始。只沿能证明实际访问集合的整数运算
    // 传递范围。按解释器的 i32 回绕求端点，跨过回绕分界时不能把两端之间全部当成必经。
    fn mapped(self, op: &str, n: i32, reversed: bool) -> Option<Self> {
        let apply = |v: i64| {
            let (a, b) = if reversed {
                (n, v as i32)
            } else {
                (v as i32, n)
            };
            index_operation(op, a, b).map(i64::from)
        };
        let (a, b) = (apply(self.low)?, apply(self.high)?);
        let mut out = Self {
            low: a.min(b),
            high: a.max(b),
            step: (b - a).abs().max(1),
        };
        let span = self.high - self.low;
        if span <= self.step {
            return Some(out);
        }
        let n = i64::from(n);
        let scale = match op {
            "-" if reversed => -1,
            "+" | "-" => 1,
            "*" => n,
            "/" if !reversed && self.step == 1 && !(n == -1 && self.low == i64::from(i32::MIN)) => {
                // 连续整数除以非零常数只会停留或步进一格，不会跳过商之间的整数。
                out.step = 1;
                return Some(out);
            }
            "/" if !reversed && self.step % n == 0 && self.low % n == 0 => {
                out.step = (self.step / n).abs();
                return (b - a == span / n).then_some(out);
            }
            // SPEC-05：连续非负页码按周期轮流取表项。低位掩码只在等价于取余时使用。
            "%" | "&" if !reversed && self.low >= 0 && self.step == 1 => {
                let period = if op == "%" {
                    n.abs()
                } else if n >= 0 && ((n + 1) as u64).is_power_of_two() {
                    n + 1
                } else {
                    return None;
                };
                if span + 1 >= period {
                    return Some(Self {
                        low: 0,
                        high: period - 1,
                        step: 1,
                    });
                }
                if b - a != span {
                    return None;
                }
                1
            }
            _ => return None,
        };
        if b - a != span.checked_mul(scale)? {
            return None;
        }
        out.step = (self.step * scale.abs()).max(1);
        Some(out)
    }

    fn selected_types(self, table: &Initial, found: &mut BTreeSet<&'static str>) {
        let Array(Some(len), _) = table else {
            return;
        };
        if self.low < 0 || self.high >= *len as i64 {
            return;
        }
        let mut pending = vec![(table, self.low, self.high)];
        let mut seen = BTreeSet::new();
        while let Some((part, first, last)) = pending.pop() {
            let Array(_, data) = part else { continue };
            // SPEC-05：共享节点需要连同实际访问区间去重。右侧只读首项时，
            // 不能把左侧同一张表的第二项也标成已检查。
            if !seen.insert((Rc::as_ptr(data), first, last)) {
                continue;
            }
            match data.as_ref() {
                Elements::Join(split, left, right) => {
                    let split = *split as i64;
                    if first < split {
                        pending.push((left, first, last.min(split - 1)));
                    }
                    let next = split + (first - split).rem_euclid(self.step);
                    if next <= last {
                        pending.push((right, first.max(next) - split, last - split));
                    }
                }
                Elements::Slice(a, start) => {
                    pending.push((a, first + *start as i64, last + *start as i64))
                }
                // 字面量本段元素同型。遇到无法证明的元素，保留运行期检查。
                _ => {
                    found.insert(kind(&part.element(first as usize)));
                }
            }
        }
    }
}

fn index_operation(op: &str, a: i32, b: i32) -> Option<i32> {
    match expr::binary(op, Value::Int(a), Value::Int(b)).ok()? {
        Value::Int(v) => Some(v),
        _ => None,
    }
}

// SPEC-05：用首项、相邻项、末项验证起点、步长和终点。若回绕或运算破坏等差关系，
// 这些下标仍确实会被访问，但绝不将它们之间的整数视作必经。不同循环的下标不能逐项相加。
#[derive(Clone, Copy)]
struct Indices {
    owner: usize,
    points: [i32; 3],
    range: Option<IndexRange>,
}

impl Indices {
    fn sequence(owner: usize, first: i64, last: i64, step: i64) -> Self {
        Self {
            owner,
            points: [
                first as i32,
                if first == last {
                    first as i32
                } else {
                    (first + step) as i32
                },
                last as i32,
            ],
            range: Some(IndexRange {
                low: first.min(last),
                high: first.max(last),
                step: step.abs(),
            }),
        }
    }

    fn map(self, op: &str, n: i32, reverse: bool) -> Option<Self> {
        let mut out = self;
        for v in &mut out.points {
            *v = if reverse {
                index_operation(op, n, *v)?
            } else {
                index_operation(op, *v, n)?
            };
        }
        out.range = self.range.and_then(|r| r.mapped(op, n, reverse));
        Some(out)
    }

    fn combine(mut self, op: &str, other: Self) -> Option<Self> {
        if self.owner != other.owner {
            return None;
        }
        for (v, right) in self.points.iter_mut().zip(other.points) {
            *v = index_operation(op, *v, right)?;
        }
        self.range = None;
        Some(self)
    }

    fn selected_types(self, table: &Initial, found: &mut BTreeSet<&'static str>) {
        if let Some(range) = self.range {
            range.selected_types(table, found);
        }
        for point in self.points {
            if let Ok(i) = usize::try_from(point) {
                found.insert(kind(&table.element(i)));
            }
        }
    }
}

// SPEC-05：记录每个操作数自己的来源。访问区间中有非整数项，只能证明它不能当整数用，
// 不能把它视为每一轮的实际值来决定条件、比较结果或其余实参。
#[derive(Clone)]
enum Series {
    Indices(Vec<Indices>),
    Elements(BTreeSet<&'static str>),
}

struct Slot {
    value: Operand,
    series: Option<Series>,
}

impl Slot {
    fn plain(value: Operand) -> Self {
        Self {
            value,
            series: None,
        }
    }

    fn integer_kind(&self) -> &'static str {
        self.kind_except(UNKNOWN)
    }

    // SPEC-05/30：空值可作省略的切片边界，小数可作摇杆极角。这些例外不能掩盖
    // 同一位置实际使用的布尔值。只向对应的消费指令报告与其要求冲突的类型。
    fn kind_except(&self, exception: &str) -> &'static str {
        if let Some(Series::Elements(types)) = &self.series
            && let Some(ty) = types.iter().find(|&&v| v != "INT" && v != exception)
        {
            return ty;
        }
        kind(&self.value)
    }

    // SPEC-05：下标两边都可能是计数器。只有相同的读操作才能按同一个变量化简。
    fn binary(&self, op: &str, rhs: &Self, same_read: bool) -> Option<Series> {
        use Series::{Elements, Indices};
        let range: Option<Vec<_>> = match (&self.series, &rhs.series, &self.value, &rhs.value) {
            (Some(Indices(r)), _, _, Some(Known(Value::Int(n)))) => {
                r.iter().map(|v| v.map(op, *n, false)).collect()
            }
            (_, Some(Indices(r)), Some(Known(Value::Int(n))), _) => {
                r.iter().map(|v| v.map(op, *n, true)).collect()
            }
            (Some(Indices(r)), Some(Indices(_)), _, _) if same_read && matches!(op, "+" | "-") => r
                .iter()
                .map(|v| v.map("*", if op == "+" { 2 } else { 0 }, false))
                .collect(),
            (Some(Indices(a)), Some(Indices(b)), _, _) if a.len() == b.len() => {
                a.iter().zip(b).map(|(x, y)| x.combine(op, *y)).collect()
            }
            // 数值运算不能把布尔值、字符串或浮点数变成整数。比较只产生布尔值，
            // 不能将某次比较的输入类型用作分支是否会执行的依据。
            (Some(Elements(ty)), _, _, _) | (_, Some(Elements(ty)), _, _)
                if !matches!(op, "==" | "!=" | "<" | "<=" | ">" | ">=") =>
            {
                return Some(Elements(ty.clone()));
            }
            _ => None,
        };
        range.map(Indices)
    }
}

// SPEC-05：只读扫描编译后的操作数，不执行脚本。独立保存调用处的局部变量、
// 剩余表达式和跳转位置，这样形参与计数器都不会覆盖其它调用或根变量。
#[derive(Default)]
struct TypeFrame<'a> {
    code: std::ops::Range<usize>,
    function: Option<&'a Function>,
    stack: Vec<Slot>,
    locals: BTreeMap<Symbol<'a>, Operand>,
    joined: BTreeMap<&'a [usize], BTreeMap<Key<'a>, Vec<&'a [usize]>>>,
    result: Option<Operand>,
    result_series: Option<Series>,
    incoming: BTreeSet<usize>,
    uncertain_until: usize,
    short: BTreeMap<usize, bool>,
    empty_loop: Option<bool>,
    conditional_call: bool,
    cached_args: Option<Vec<Value>>,
    ranges: BTreeMap<Symbol<'a>, Vec<Indices>>,
    guarded: BTreeMap<usize, Vec<Indices>>,
    copies: BTreeMap<Key<'a>, (&'a [usize], Series)>,
}

impl<'a> TypeFrame<'a> {
    fn new(code: std::ops::Range<usize>, function: Option<&'a Function>) -> Self {
        Self {
            incoming: BTreeSet::from([code.start]),
            code,
            function,
            ..Self::default()
        }
    }

    // SPEC-05：每次只前进一条编译指令，绝不沿回边展开玩家循环。实参和局部赋值在
    // 本调用内已知时，可像字面量一样决定条件。跳过的分支不能污染其它路径的类型。
    fn reach(&mut self, script: &ScriptProgram, pc: usize) -> Reach {
        if !self.incoming.remove(&pc) {
            return Reach::Skipped;
        }
        let reach = if pc < self.uncertain_until {
            Reach::Conditional
        } else {
            Reach::Direct
        };
        let (target, jump) = match script.code[pc].op {
            Op::Halt | Op::Return => return reach,
            Op::Jump(to) if to < pc => {
                if let Op::LoopTest { target, .. } = script.code[to + 1].op {
                    self.incoming.insert(target);
                } else if script.while_test(&script.code[to]).is_some() {
                    // SPEC-05：WHILE 首次为真不能证明下一拍仍然为真。正文或函数会改写
                    // 条件，正常退出仍须检查 END 后的语句；BREAK 已另有独立跳转。
                    self.incoming.insert(pc + 1);
                }
                return reach;
            }
            Op::Jump(to) => (to, Some(true)),
            Op::Branch { target, truth } => {
                let decision = self
                    .stack
                    .last()
                    .and_then(|v| v.value.as_ref()?.truth())
                    .map(|v| v == truth);
                (target, decision)
            }
            Op::LoopTest { target, .. } => (target, self.empty_loop.take()),
            _ => {
                self.incoming.insert(pc + 1);
                return reach;
            }
        };
        if jump != Some(true) {
            self.incoming.insert(pc + 1);
        }
        if jump != Some(false) {
            self.incoming.insert(target);
            if jump.is_none() || reach == Reach::Conditional {
                self.uncertain_until = self.uncertain_until.max(target);
            }
        }
        reach
    }
}

impl ScriptProgram {
    // SPEC-05：在计数器与常量的比较分界切段。同段内每次迭代走
    // 相同的 IF/ELIF/ELSE、BREAK 和 CONTINUE，按编译跳转只收集实际到达的读操作。
    // 分段次数取决于脚本中的比较，不随玩家填写的循环次数增长。不执行函数或设备指令。
    fn guarded_reads(
        &self,
        out: &mut BTreeMap<usize, Vec<Indices>>,
        name: &str,
        end: usize,
        owner: usize,
        [a, b, s]: [i64; 3],
    ) {
        let start = owner + 3;
        let count = (b - a) / s + 1;
        let mut cuts = BTreeSet::from([0, count]);
        let mut conditions = BTreeMap::new();
        for pc in start..end - 3 {
            let ins = &self.code[pc];
            match ins.op {
                Op::LoopInit(_) | Op::Return | Op::Halt => return,
                Op::Jump(to) if to <= pc => return,
                Op::Branch { target, .. } => {
                    // 未知值、短路和其它计数器不可直接代入。保留常规的确定分支检查。
                    if ins.address.len().is_multiple_of(2)
                        || matches!(self.code[target].op, Op::Push(_))
                    {
                        return;
                    }
                    let Ok(test) = expr::parse(&self.signatures[&ins.address]) else {
                        return;
                    };
                    let boundary = match &test {
                        Expr::Value(_) => None,
                        Expr::Read(k) if k == name => Some(0),
                        Expr::Binary(op, l, r)
                            if matches!(op.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=") =>
                        {
                            let literal = match (&**l, &**r) {
                                (Expr::Read(k), v) | (v, Expr::Read(k)) if k == name => v,
                                _ => return,
                            };
                            let Some(n) = integer_literal(literal.clone()) else {
                                return;
                            };
                            Some(n)
                        }
                        _ => return,
                    };
                    if let Some(n) = boundary {
                        let at = (n - a) / s;
                        cuts.extend([at, at + 1].into_iter().filter(|v| (0..count).contains(v)));
                    }
                    conditions.insert(pc, test);
                }
                _ => {}
            }
        }
        let mut cuts = cuts.into_iter().peekable();
        while let Some(from) = cuts.next()
            && let Some(&until) = cuts.peek()
        {
            let first = a + s * from;
            let last = a + s * (until - 1);
            let vars = BTreeMap::from([(
                self.variable_key(&self.code[owner].address, name),
                Known(Value::Int(first as i32)),
            )]);
            let mut pc = start;
            let mut reads = Vec::new();
            while pc < end - 3 {
                let ins = &self.code[pc];
                match &ins.op {
                    Op::Jump(to) => {
                        pc = *to;
                        continue;
                    }
                    Op::Branch { target, truth } => {
                        let Some(chosen) = self
                            .initial_value(conditions[&pc].clone(), &vars, false, &ins.address)
                            .and_then(|v| v.truth())
                        else {
                            return;
                        };
                        if chosen == *truth {
                            pc = *target;
                            continue;
                        }
                    }
                    Op::Read(k) if k == name => reads.push(pc),
                    _ => {}
                }
                pc += 1;
            }
            // SPEC-05：遇到 BREAK 的分段只执行第一次。必须看完本段跳转再登记此前的读取，
            // 否则首轮按 A 就退出的脚本也会被从未访问的第二项误拦。
            let last = if pc >= end { first } else { last };
            for read in reads {
                let parts = out.entry(read).or_default();
                if let Some(prev) = parts.last_mut()
                    && i64::from(prev.points[2]) + s == first
                {
                    *prev = Indices::sequence(owner, i64::from(prev.points[0]), last, s);
                } else {
                    parts.push(Indices::sequence(owner, first, last, s));
                }
            }
            if pc >= end {
                return;
            }
        }
    }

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
            let Known(Value::Int(n)) = self.initial_value(rhs.clone(), &vars, false, addr)? else {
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

    // SPEC-05：END 前的隐式 VOID 与实际 RETURN 共用检查，函数头和尾不参与表达式运算。
    fn type_frame<'a>(&'a self, f: &'a Function) -> TypeFrame<'a> {
        let Op::Jump(end) = self.code[f.entry - 1].op else {
            unreachable!()
        };
        TypeFrame::new(f.entry + 1..end - 2, Some(f))
    }

    /// 检查编译程序中可确定的循环次数、上下界、步长及动作毫秒数等类型。
    /// `inputs` 按动态整数检查，其中 `_` 参数按整条替换处理，单 `$` 按运行期覆盖处理。
    /// 只读，不代入实际值。类型冲突返回源文件与行号。
    pub fn validate_automation_types(&self, inputs: &[&str]) -> Result<(), ScriptError> {
        self.validate_automation_types_with_replacements(inputs, inputs)
    }

    /// SPEC-05/09/31：`inputs` 是按动态整数检查的入口名，`replacements` 指定其中会整条
    /// 替换的 `_` 参数。自动任务的合法声明只有固定数字，传空切片以保留普通表达式的写入。
    /// 不执行脚本。循环计数器、只读常量、返回路径或操作数冲突时返回源文件与行号。
    pub fn validate_automation_types_with_replacements(
        &self,
        inputs: &[&str],
        replacements: &[&str],
    ) -> Result<(), ScriptError> {
        // SPEC-30：地址前缀区分函数、分支和计数器。入口和库按定义处区分单 $，
        // 与解释器相同，形参与计数器只在正文里遮蔽同名外层变量。
        let mut has_index = false;
        let mut counters = BTreeSet::new();
        let mut assigned = BTreeSet::new();
        let mut repeated = BTreeSet::new();
        let mut called = BTreeSet::new();
        for ins in &self.code {
            match &ins.op {
                Op::Index => has_index = true,
                Op::Call(name, _) => {
                    called.insert(name);
                }
                Op::Set(name) => {
                    let key = self.variable_key(&ins.address, name.as_str());
                    assigned.insert(key);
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
        // SPEC-05/30：不同入口调用有各自的实参，不能因复用内层调用行而漏掉后一组。
        // 仅沿新的调用点组合向下检查，未调用函数仍按声明检查内部语法。
        // 若函数只读写自己的形参且没有其它调用，相同实参可复用已核验的标量返回类型。
        let independent: BTreeSet<_> = self
            .functions
            .values()
            .filter(|f| {
                f.external_module.is_none()
                    && !f.returns.ends_with("[]")
                    && self.type_frame(f).code.all(|pc| match &self.code[pc].op {
                        Op::Read(key) | Op::Set(key) => {
                            f.parameters.iter().any(|(param, _)| param == key)
                        }
                        Op::Call(..) => false,
                        _ => true,
                    })
            })
            .map(|f| f.entry)
            .collect();
        // SPEC-05/30：读取外层表或注入量需要按本次调用检查，但不会改变计数器或表。
        // 包装函数间接改写根变量也会使先前复制的下标失效。
        let preserves_variables = |name: &str| {
            self.functions.get(name).is_none_or(|f| {
                f.external_module.is_none()
                    && (independent.contains(&f.entry) || !self.may_write_variables(name))
            })
        };
        // SPEC-05/31：普通程序显式整条替换时，只有入口直接赋值里的调用会消失。
        // IF/ELIF 的条件地址多一层，其中的 `_参数 == 函数()` 必须保留实际调用。
        let replaces_rhs = |addr: &[usize]| {
            !replacements.is_empty()
                && addr[0] + 1 == self.units.len()
                && addr.len().is_multiple_of(2)
                && matches!(
                    assignment(&self.signatures[addr]),
                    Some((key, "=", _)) if key.starts_with('_') && replacements.contains(&key)
                )
        };
        let mut previous_args: BTreeMap<usize, (Vec<Value>, Operand)> = BTreeMap::new();
        let mut root = BTreeMap::new();
        let mut checked = BTreeSet::new();
        let mut visited = BTreeSet::new();
        let mut unused = self.functions.iter();
        let mut parents: Vec<TypeFrame> = Vec::new();
        let mut frame = TypeFrame::new(0..self.code.len(), None);
        loop {
            let Some(pc) = frame.code.next() else {
                if let Some(f) = frame.function {
                    if frame.incoming.contains(&frame.code.end)
                        && !matches!(f.returns.as_str(), "VOID" | "STRING")
                        && !parents.is_empty()
                    {
                        let loc = &self.code[f.entry].location;
                        let name = self
                            .functions
                            .iter()
                            .find(|(_, g)| g.entry == f.entry)
                            .unwrap()
                            .0;
                        return Err(ScriptError::new(
                            "SCRIPT_COMPILE",
                            format!("函数 {name} 并非所有路径都返回 {} 值", f.returns),
                            loc,
                        ));
                    }
                    if let Some(mut caller) = parents.pop() {
                        // SPEC-05/30：同一批实参与同一路径返回的确定整数可用于后续条件。
                        // 数组仍保留实际元素，STRING/VOID 等可能有转换的结果只用声明类型。
                        let result = frame
                            .result
                            .flatten()
                            .or_else(|| Some(declared(&f.returns)));
                        if let Some(args) = frame.cached_args {
                            previous_args.insert(f.entry, (args, result.clone()));
                        }
                        caller.stack.push(Slot {
                            value: result,
                            series: frame.result_series,
                        });
                        frame = caller;
                        continue;
                    }
                }
                let Some((_, f)) = unused.find(|(name, f)| {
                    !called.contains(*name)
                        && f.external_module.is_none()
                        && !visited.contains(&f.entry)
                }) else {
                    break;
                };
                frame = self.type_frame(f);
                frame.conditional_call = true;
                let owner = self.code[f.entry].address.as_slice();
                for (name, ty) in &f.parameters {
                    frame.locals.insert(
                        (owner, self.variable_key(owner, name.as_str())),
                        Some(declared(ty)),
                    );
                }
                continue;
            };
            let ins = &self.code[pc];
            let addr = ins.address.as_slice();
            let body = frame.function.is_some();
            if !body && self.in_function(addr) {
                continue;
            }
            if ins.phase == 0 {
                frame.stack.clear();
            }
            let reach = frame.reach(self, pc);
            let stack = &mut frame.stack;
            let symbols = &mut frame.locals;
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
                (1..addr.len())
                    .rev()
                    .find_map(|i| {
                        let owner = &addr[..i];
                        symbols.get(&(owner, key)).map(|kind| (owner, kind.clone()))
                    })
                    .or_else(|| root.get(&key).cloned().map(|value| (&addr[..0], value)))
            };
            let mut series = None;
            let result = match &ins.op {
                Op::Push(v) => {
                    if let Some(unknown) = frame.short.remove(&pc) {
                        if unknown {
                            stack.pop();
                            Some(DynamicBool)
                        } else {
                            continue;
                        }
                    } else {
                        Some(Known(v.clone()))
                    }
                }
                Op::Read(name) if name.starts_with('@') || name.eq_ignore_ascii_case("$$TIME") => {
                    Some(DynamicInt)
                }
                Op::Read(name) => {
                    let key = self.variable_key(addr, name.as_str());
                    // SPEC-30：从未有赋值来源的变量在 Rust 中读作整数零。可能来自别的分支时仍保留未知。
                    // SPEC-05：函数取根变量时，主流程计数器只在循环体内暂时遮蔽同名变量。
                    // 外层反复改写的根值不能代表后续调用，按实际类型检查每个可能出口。
                    let mut value = binding(key);
                    if body
                        && value.as_ref().is_none_or(|(owner, _)| owner.is_empty())
                        && let Some(main) = parents.first()
                    {
                        let site = &self.code[main.code.start - 1].address;
                        if let Some(counter) = (2..site.len()).rev().find_map(|i| {
                            main.locals
                                .get(&(&site[..i], key))
                                .filter(|_| counters.contains(&(&site[..i], key)))
                        }) {
                            value = Some((&addr[..0], counter.clone()));
                        }
                    }
                    if value.is_none() && !assigned.contains(&key) {
                        stack.push(Slot::plain(Some(DynamicInt)));
                        continue;
                    }
                    if let Some((owner, _)) = &value
                        && reach == Reach::Direct
                    {
                        series = frame
                            .ranges
                            .get(&(*owner, key))
                            .cloned()
                            .map(Series::Indices);
                        if series.is_none()
                            && !counters.contains(&(*owner, key))
                            && let Some((scope, fact)) = frame.copies.get(&key)
                            && addr.starts_with(scope)
                        {
                            series = Some(fact.clone());
                        }
                    }
                    if reach != Reach::Skipped
                        && let Some(proof) = frame.guarded.remove(&pc)
                    {
                        series = Some(Series::Indices(proof));
                    }
                    value.and_then(|(owner, v)| {
                        if in_repeat(key)
                            || owner.is_empty()
                                && parents.iter().any(|caller| {
                                    let call = &self.code[caller.code.start - 1].address;
                                    (2..call.len())
                                        .step_by(2)
                                        .any(|i| repeated.contains(&(&call[..i], key)))
                                })
                        {
                            v.as_ref().map(|_| declared(kind(&v)))
                        } else {
                            v
                        }
                    })
                }
                Op::Set(name) => {
                    let Slot { value, series } = stack.pop().unwrap();
                    let key = self.variable_key(addr, name.as_str());
                    let input = !key.0 && inputs.contains(&name.as_str());
                    if reach == Reach::Skipped {
                        // 未选分支自身仍按原版检查类型，其赋值不能改写已选分支的值。
                        if addr.len() > 2 {
                            symbols.insert((&addr[..addr.len() - 1], key), value);
                        }
                        continue;
                    }
                    // SPEC-05：同一循环帧中直接把不同类型的元素写给同一变量，解释器在赋值
                    // 行就会停机。不能指向下一次按键，也不能把比较或数值转换前的类型当作赋值结果。
                    if !input
                        && matches!(self.code[pc - 1].op, Op::Index)
                        && let Some(Series::Elements(types)) = &series
                        && types.len() > 1
                    {
                        return Err(error(format!("不能修改变量 {name} 的类型")));
                    }
                    // SPEC-05：临时下标只在本轮赋值以后的同一块内有效，重写和离开块后都不能沿用。
                    frame.copies.remove(&key);
                    if !input
                        && reach == Reach::Direct
                        && let Some(fact) = series
                    {
                        frame.copies.insert(key, (&addr[..addr.len() - 1], fact));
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
                            && matches!(before, "ARRAY" | "INT" | "STRING" | "BOOL" | "DOUBLE")
                        {
                            // 分支本身可能不进入，但本臂的后续赋值确定覆盖同臂首次写入。
                            let exact = (reach == Reach::Direct || owner.len() == addr.len() - 1)
                                && !input
                                && !(owner.is_empty() && frame.conditional_call);
                            let updated = if exact && in_repeat(key) {
                                self.repeated_index(pc, name, &previous)
                                    .or_else(|| Some(declared(before)))
                            } else if exact {
                                value
                            } else {
                                Some(declared(before))
                            };
                            if owner.is_empty() {
                                root.insert(key, updated);
                            } else {
                                symbols.insert((owner, key), updated);
                            }
                        } else if before != after && before != UNKNOWN && after != UNKNOWN && !input
                        {
                            // SPEC-09：入口开关由对应模式校验。未启用的开关不能阻止其他模式启动。
                            return Err(error(format!("不能把 {after} 赋给 {before} 变量 {name}")));
                        }
                    } else {
                        // SPEC-30：WHILE 与外层共享作用域，只有 IF 分支、FOR 和函数会新建局部作用域。
                        let mut depth = addr.len() - 2;
                        // SPEC-05/30：运行期只有函数建立调用帧。必经分支中新建的变量在
                        // ENDIF 后仍是原类型。条件未知时按词法范围检查，不能覆盖外层。
                        if reach == Reach::Direct {
                            // SPEC-30：与解释器同用当前帧和主帧。函数首次写入 $$ 也直接
                            // 进入主帧，条件调用和未调用函数不能制造一个已经生效的值。
                            let global = name.starts_with("$$")
                                || self.import_globals.contains(&(key.0, name.clone()));
                            depth = if body && (!global || frame.conditional_call) {
                                2
                            } else {
                                0
                            };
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
                            && (input || reach != Reach::Direct)
                        {
                            Some(DynamicInt)
                        } else {
                            value
                        };
                        if owner.is_empty() {
                            root.insert(key, ty);
                        } else {
                            // SPEC-05：若 IF 的每个出口均给新变量赋同型值，越过 ENDIF 仍有
                            // 该类型。缺 ELSE 或任一分支类型不同，不能据某次注入猜测结果。
                            if reach == Reach::Conditional
                                && depth > 0
                                && addr.len() == (if body { 6 } else { 4 })
                                && head(&self.signatures[&addr[..depth]]).0 == "IF"
                            {
                                frame
                                    .joined
                                    .entry(&addr[..depth])
                                    .or_default()
                                    .entry(key)
                                    .or_default()
                                    .push(owner);
                            }
                            symbols.insert((owner, key), ty);
                        }
                    }
                    continue;
                }
                Op::Mark if reach == Reach::Direct => {
                    if let Some(vars) = frame.joined.remove(addr) {
                        for (key, arms) in vars {
                            let mut last = addr.to_vec();
                            last.push(2 * (arms.len() - 1));
                            // SPEC-05：按最后一次写入合并，不能让两臂的首次声明覆盖实际返回的表。
                            let ty = arms
                                .into_iter()
                                .map(|owner| symbols[&(owner, key)].clone())
                                .reduce(|a, b| common_type(&a, &b))
                                .flatten();
                            if ty.is_some()
                                && self.signatures.get(&last).is_some_and(|v| v == "ELSE")
                            {
                                if body {
                                    symbols.insert((&addr[..3], key), ty);
                                } else {
                                    root.insert(key, ty);
                                }
                            }
                        }
                    }
                    continue;
                }
                // SPEC-05：跳过的短路右侧不执行检查。条件未定时只保留两臂共有的 BOOL。
                Op::Branch { target, truth } => {
                    let condition = stack
                        .pop()
                        .and_then(|slot| slot.value)
                        .and_then(|v| v.truth());
                    if matches!(self.code[*target].op, Op::Push(Value::Bool(_))) {
                        if condition == Some(*truth) {
                            frame.code.start = *target;
                        } else {
                            frame.short.insert(*target, condition.is_none());
                        }
                    }
                    continue;
                }
                Op::Bool => {
                    let v = stack
                        .pop()
                        .and_then(|slot| slot.value)
                        .and_then(|v| v.truth());
                    Some(v.map_or(DynamicBool, |v| Known(Value::Bool(v))))
                }
                Op::Unary(op) => {
                    let slot = stack.pop().unwrap();
                    let v = slot.value;
                    if let Some(Series::Elements(_)) = slot.series
                        && op != "not"
                    {
                        series = slot.series;
                    } else if let Some(Series::Indices(r)) = slot.series {
                        series = match op.as_str() {
                            "+" => Some(r),
                            "-" => r.into_iter().map(|v| v.map("-", 0, true)).collect(),
                            "~" => r.into_iter().map(|v| v.map("-", -1, true)).collect(),
                            _ => None,
                        }
                        .map(Series::Indices);
                    }
                    match op.as_str() {
                        "not" => Some(
                            v.as_ref()
                                .and_then(Initial::truth)
                                .map_or(DynamicBool, |v| Known(Value::Bool(!v))),
                        ),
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
                    let same = matches!(
                        (&self.code[pc - 2].op, &self.code[pc - 1].op),
                        (Op::Read(x), Op::Read(y)) if x == y
                    );
                    series = a.binary(op, &b, same);
                    binary(op, a.value, b.value).map_err(error)?
                }
                Op::Call(name, n) => {
                    let args = &stack[stack.len() - n..];
                    let ty = match name.to_ascii_uppercase().as_str() {
                        "WAIT" | "BEEP" | "RAND" => {
                            for arg in args {
                                integer(arg.integer_kind())?;
                            }
                            if name.eq_ignore_ascii_case("RAND") {
                                Some(DynamicInt)
                            } else {
                                Some(Known(Value::Void))
                            }
                        }
                        "LEN" if !matches!(kind(&args[0].value), UNKNOWN | "STRING" | "ARRAY") => {
                            return Err(error("LEN 需要字符串或数组".into()));
                        }
                        // SPEC-05：长度只取已有元数据，不为预检复制或展开数组。
                        "LEN" => Some(match &args[0].value {
                            Some(Array(Some(n), _) | Text(Some(n))) => Known(Value::Int(*n as i32)),
                            Some(Known(Value::Text(v))) => {
                                Known(Value::Int(v.chars().count() as i32))
                            }
                            _ => DynamicInt,
                        }),
                        "TIME" => Some(DynamicInt),
                        // FR-24：OCR 由宿主识别，前四参是整数坐标，第五参为语言名，返回文本。
                        "OCR" => {
                            for arg in &args[..4] {
                                integer(arg.integer_kind())?;
                            }
                            check("STRING", &args[4].value)?;
                            Some(Text(None))
                        }
                        "PRINT" | "ALERT" => Some(Known(Value::Void)),
                        "APPEND" => match (&args[0].value, &args[1].value) {
                            (Some(a @ Array(Some(_), _)), Some(v)) => Some(
                                a.clone()
                                    .append(v.clone(), false)
                                    .ok_or_else(|| error("APPEND 元素类型与数组不符".into()))?,
                            ),
                            _ if matches!(kind(&args[0].value), "ARRAY" | UNKNOWN) => {
                                Some(declared("ARRAY"))
                            }
                            _ => return Err(error("APPEND 需要数组".into())),
                        },
                        _ => {
                            let f = &self.functions[name];
                            let owner = self.code[f.entry].address.as_slice();
                            for ((_, expected), actual) in f.parameters.iter().zip(args) {
                                if expected == "INT" {
                                    integer(actual.integer_kind())?;
                                } else {
                                    check(expected, &actual.value)?;
                                }
                            }
                            // SPEC-05：未执行的调用不能改写根变量，也不能替代后续实际调用的检查。
                            let invoked = reach != Reach::Skipped && !replaces_rhs(addr);
                            if invoked && !frame.copies.is_empty() && !preserves_variables(name) {
                                // SPEC-05：调用可能在本轮按键前改写临时下标，原先复制的值不再可信。
                                frame.copies.clear();
                            }
                            let cache_args = if invoked && independent.contains(&f.entry) {
                                args.iter()
                                    .map(|arg| match &arg.value {
                                        Some(Known(v)) => Some(v.clone()),
                                        _ => None,
                                    })
                                    .collect::<Option<Vec<_>>>()
                            } else {
                                None
                            };
                            if let Some((previous, value)) = previous_args.get(&f.entry)
                                && cache_args.as_ref() == Some(previous)
                            {
                                stack.truncate(stack.len() - n);
                                stack.push(Slot::plain(value.clone()));
                                continue;
                            }
                            // SPEC-05/30：同一行可经多层包装收到不同实参。沿途只要有一个
                            // 调用点从未到达过本行，就检查这次调用。按源码位置对去重而非
                            // 展开所有路径，避免分叉后反复汇合时出现指数开销。递归只看签名。
                            if invoked
                                && f.external_module.is_none()
                                && !parents
                                    .iter()
                                    .filter_map(|p| p.function)
                                    .chain(frame.function)
                                    .any(|outer| outer.entry == f.entry)
                                && (parents.is_empty()
                                    || parents
                                        .iter()
                                        .rev()
                                        .any(|p| checked.insert((pc, p.code.start - 1))))
                            {
                                let mut inner = self.type_frame(f);
                                inner.cached_args = cache_args;
                                // SPEC-05：计数器或偏移可以是任意一个实参，不能拿最后一项代替所有形参。
                                if args
                                    .iter()
                                    .any(|arg| matches!(arg.series, Some(Series::Indices(_))))
                                    && inner
                                        .code
                                        .clone()
                                        .all(|i| !matches!(self.code[i].op, Op::Set(_)))
                                {
                                    for ((param, ty), arg) in f.parameters.iter().zip(args) {
                                        if ty == "INT"
                                            && let Some(Series::Indices(range)) = &arg.series
                                        {
                                            inner.ranges.insert(
                                                (owner, self.variable_key(owner, param.as_str())),
                                                range.clone(),
                                            );
                                        }
                                    }
                                }
                                inner.conditional_call = frame.conditional_call
                                    || reach != Reach::Direct
                                    || (2..addr.len()).step_by(2).any(|d| {
                                        let (op, count) = head(&self.signatures[&addr[..d]]);
                                        op == "WHILE" || op == "FOR" && count != "1"
                                    });
                                for ((param, ty), arg) in f.parameters.iter().zip(args) {
                                    let value = if ty == "STRING" && kind(&arg.value) != "STRING" {
                                        Some(Text(None))
                                    } else {
                                        arg.value.clone()
                                    };
                                    inner.locals.insert(
                                        (owner, self.variable_key(owner, param.as_str())),
                                        value,
                                    );
                                }
                                visited.insert(f.entry);
                                stack.truncate(stack.len() - n);
                                parents.push(std::mem::replace(&mut frame, inner));
                                continue;
                            }
                            Some(declared(&f.returns))
                        }
                    };
                    stack.truncate(stack.len() - n);
                    ty
                }
                Op::Array(n) => {
                    // SPEC-05：字面量本身必须同型，即使随后只取 LEN。异型拼接走加法。
                    let mut known = stack[stack.len() - n..]
                        .iter()
                        .map(|arg| kind(&arg.value))
                        .filter(|v| *v != UNKNOWN);
                    if let Some(first) = known.next()
                        && known.any(|v| v != first)
                    {
                        return Err(error("数组元素类型必须一致".into()));
                    }
                    let items: Option<Vec<_>> =
                        stack.drain(stack.len() - n..).map(|s| s.value).collect();
                    Some(items.map_or_else(
                        || declared("ARRAY"),
                        |v| Array(Some(*n), Rc::new(Elements::Items(v))),
                    ))
                }
                Op::Index | Op::Slice => {
                    let bound = |slot: &Slot| {
                        let actual = slot.kind_except(if matches!(ins.op, Op::Slice) {
                            "VOID"
                        } else {
                            UNKNOWN
                        });
                        let v = slot.value.clone();
                        // SPEC-05：只有切片可省略边界，普通下标不能用 WAIT 等 VOID 结果。
                        if matches!(ins.op, Op::Index) || actual != "VOID" {
                            integer(actual)?;
                        }
                        Ok::<_, ScriptError>(v.unwrap_or(DynamicInt))
                    };
                    let end = if matches!(ins.op, Op::Slice) {
                        Some(bound(&stack.pop().unwrap())?)
                    } else {
                        None
                    };
                    let index = stack.pop().unwrap();
                    let start = bound(&index)?;
                    let sequence = index.series;
                    let target = stack.pop().unwrap().value;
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
                        // SPEC-05：同型表已知全部元素类型，尤其共享拼接的大表不必再按步长求交。
                        let common = target.as_ref().and_then(common_element);
                        if common.is_none()
                            && let Some(Series::Indices(indices)) = sequence
                            && let Some(table) = &target
                        {
                            let mut types = BTreeSet::new();
                            for part in indices {
                                part.selected_types(table, &mut types);
                            }
                            types.remove(UNKNOWN);
                            if !types.is_empty() {
                                series = Some(Series::Elements(types));
                            }
                        }
                        common
                    }
                }
                Op::SetIndex { depth, op } => {
                    // FR-24：栈上依次为下标、新值和最后读取的数组。只在类型确定时报错，
                    // 结果保留长度与共同元素类型，不沿用被覆盖元素的旧值。
                    let container = stack.pop().unwrap().value;
                    let value = stack.pop().unwrap();
                    let indices = stack.split_off(stack.len() - depth);
                    for index in &indices {
                        integer(index.integer_kind())?;
                    }
                    let mut element = container.clone();
                    for index in &indices {
                        if !matches!(kind(&element), "ARRAY" | UNKNOWN) {
                            return Err(error("数组元素赋值要求数组变量".into()));
                        }
                        element = match (&element, &index.value) {
                            (Some(array), Some(Known(Value::Int(i)))) => usize::try_from(*i)
                                .ok()
                                .and_then(|n| array.element(n))
                                .or_else(|| common_element(array)),
                            (Some(array), _) => common_element(array),
                            (None, _) => None,
                        };
                    }
                    let mut new = value.value.clone();
                    if let Some(op) = op {
                        new = binary(op, element.clone(), new).map_err(error)?;
                    }
                    let (old, new_kind) = (kind(&element), kind(&new));
                    if old != UNKNOWN
                        && new_kind != UNKNOWN
                        && old != new_kind
                        && !(old == "DOUBLE" && new_kind == "INT")
                    {
                        return Err(error("数组元素类型必须一致".into()));
                    }
                    Some(match container {
                        Some(array @ (Array(..) | Known(Value::Array(_)))) => {
                            let len = match &array {
                                Array(len, _) => *len,
                                Known(Value::Array(items)) => Some(items.len()),
                                _ => None,
                            };
                            // 共同元素只保留类型，被覆盖元素的旧值不能再决定分支或下标。
                            Array(len, Rc::new(Elements::Dynamic(common_element(&array))))
                        }
                        _ => declared("ARRAY"),
                    })
                }
                Op::Return if body => {
                    let ty = &frame.function.unwrap().returns;
                    let slot = stack.pop().unwrap();
                    if ty == "INT" {
                        integer(slot.integer_kind())?;
                    }
                    let value = slot.value;
                    check(ty, &value)?;
                    if reach != Reach::Skipped
                        && (ty.ends_with("[]") || matches!(ty.as_str(), "INT" | "BOOL" | "DOUBLE"))
                    {
                        // SPEC-05：单一路径把计数器计算结果作为下标返回时，调用者仍使用同一批下标。
                        // 多个出口或当前调用内部的独立循环不能把某一条路径的证据带回去。
                        frame.result_series = if reach == Reach::Direct
                            && frame.result.is_none()
                            && ty == "INT"
                            && addr.len() == 4
                        {
                            slot.series
                        } else {
                            None
                        };
                        frame.result = Some(match frame.result.take() {
                            None => value,
                            Some(other) => common_type(&other, &value),
                        });
                    }
                    continue;
                }
                Op::LoopInit(counter) => {
                    for operand in stack.iter() {
                        integer(operand.integer_kind())?;
                    }
                    // SPEC-05：单轮计数器才是确定下标，判下一步时与解释器同用 i64。
                    let values: Vec<_> = stack.iter().map(|arg| arg.value.as_ref()).collect();
                    let bounds = match values.as_slice() {
                        [Some(Known(Value::Int(n)))] => Some((1, *n, 1)),
                        [
                            Some(Known(Value::Int(a))),
                            Some(Known(Value::Int(b))),
                            Some(Known(Value::Int(s))),
                        ] if *s != 0 => Some((*a, *b, *s)),
                        _ => None,
                    };
                    let mut index = DynamicInt;
                    frame.empty_loop = bounds.map(|(a, b, s)| {
                        let past = |n: i64| {
                            if s > 0 {
                                n > i64::from(b)
                            } else {
                                n < i64::from(b)
                            }
                        };
                        if !past(a.into()) && past(i64::from(a) + i64::from(s)) {
                            index = Known(Value::Int(a));
                        }
                        past(a.into())
                    });
                    if let Some(name) = counter {
                        let key = (addr, self.variable_key(addr, name.as_str()));
                        // SPEC-05：只有必经的读取才可使用完整范围。BREAK、CONTINUE、提前返回或可能改写
                        // 根变量的调用会中断证明。普通赋值按实际变量失效，不丢掉无关计数器的范围。
                        // 未使用下标的脚本不需要按计数器拆分分支。
                        if has_index
                            && frame.empty_loop == Some(false)
                            && matches!(index, DynamicInt)
                            && let Some((a, b, s)) = bounds
                            // loop_block 在 LoopInit 后发 Mark、LoopTest，出口前一条是回边。
                            && let Op::LoopTest { target, .. } = self.code[pc + 2].op
                        {
                            let (a, b, s) = (i64::from(a), i64::from(b), i64::from(s));
                            // SPEC-05：跳到 NEXT 或出口的指令可能跳过某次读取。能按检测到的分界
                            // 核对实际读取时使用分段结果，无法判断退出点时只保留第一次必经的下标。
                            let mut complete = true;
                            let mut guarded = false;
                            for ins in &self.code[pc + 3..target - 1] {
                                match &ins.op {
                                    Op::Branch { .. } => guarded = true,
                                    Op::Jump(to) if *to >= target - 3 => {
                                        complete = false;
                                        guarded = true;
                                    }
                                    Op::Return | Op::Halt => {
                                        complete = false;
                                        guarded = false;
                                        break;
                                    }
                                    Op::Call(name, _) if !preserves_variables(name) => {
                                        complete = false;
                                        guarded = false;
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                            if guarded && reach == Reach::Direct {
                                self.guarded_reads(&mut frame.guarded, name, target, pc, [a, b, s]);
                            }
                            let last = if complete { a + (b - a) / s * s } else { a };
                            frame
                                .ranges
                                .insert(key, vec![Indices::sequence(pc, a, last, s)]);
                        }
                        counters.insert(key);
                        symbols.insert(key, Some(index));
                    }
                    continue;
                }
                Op::Stick { polar, timed, .. } => {
                    // SPEC-30：录制坐标为整数；手写极角仍支持小数，不能套用时长规则。
                    if *timed {
                        integer(stack.pop().unwrap().integer_kind())?;
                    }
                    for v in stack
                        .iter()
                        .map(|slot| slot.kind_except(if *polar { "DOUBLE" } else { UNKNOWN }))
                    {
                        if !*polar || v != "DOUBLE" {
                            integer(v)?;
                        }
                    }
                    continue;
                }
                Op::Wait | Op::Button { timed: true, .. } => {
                    integer(stack.pop().unwrap().integer_kind())?;
                    continue;
                }
                _ => continue,
            };
            stack.push(Slot {
                value: result,
                series,
            });
        }
        Ok(())
    }
}
