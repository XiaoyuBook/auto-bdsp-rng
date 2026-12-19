use std::fmt;

/// 表达式值。整数按 EasyCon 的有符号 32 位规则运算；指针是不透明的宿主句柄。
#[derive(Clone, Debug, PartialEq)]
pub enum ScriptValue {
    Void,
    Bool(bool),
    Int(i32),
    Double(f64),
    Text(String),
    Array(Vec<ScriptValue>),
    Pointer(u64),
}

pub(crate) use ScriptValue as Value;

impl Value {
    pub(crate) fn truth(&self) -> bool {
        match self {
            Self::Void => false,
            Self::Bool(v) => *v,
            Self::Int(v) => *v != 0,
            Self::Double(v) => *v != 0.0,
            Self::Text(v) => !v.is_empty(),
            Self::Array(v) => !v.is_empty(),
            Self::Pointer(v) => *v != 0,
        }
    }

    pub(crate) fn int(&self) -> Result<i32, String> {
        if let Self::Int(v) = self {
            Ok(*v)
        } else {
            Err("需要整数".into())
        }
    }

    pub(crate) fn number(&self) -> Result<f64, String> {
        match self {
            Self::Double(v) => Ok(*v),
            _ => self.int().map(f64::from),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Void => f.write_str("void"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Double(v) => f.write_str(
                format!("{v:.2}")
                    .trim_end_matches('0')
                    .trim_end_matches('.'),
            ),
            Self::Text(v) => f.write_str(v),
            Self::Pointer(v) => write!(f, "0x{v:x}"),
            Self::Array(v) => write!(
                f,
                "[{}]",
                v.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Value(Value),
    Read(String),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Array(Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
}

#[derive(Clone, Debug)]
enum Token {
    Lit(Value),
    Name(String),
    Symbol(String),
}

fn quoted(text: &str) -> Result<(String, usize), String> {
    let mut chars = text.char_indices();
    let (_, quote) = chars.next().expect("有起始引号");
    let mut value = String::new();
    while let Some((index, ch)) = chars.next() {
        if ch == quote {
            return Ok((value, index + ch.len_utf8()));
        }
        if ch == '\\' {
            let (_, escaped) = chars.next().ok_or("字符串转义未结束")?;
            value.push(match escaped {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\'' | '"' | '\\' => escaped,
                _ => return Err(format!("无效字符串转义 \\{escaped}")),
            });
        } else {
            value.push(ch);
        }
    }
    Err("字符串未结束".into())
}

pub(crate) fn name_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

pub(crate) fn variable(name: &str) -> bool {
    let stem = name
        .strip_prefix("$$")
        .or_else(|| name.strip_prefix(['$', '_', '@']));
    stem.is_some_and(|stem| !stem.is_empty() && stem.chars().all(name_char))
}

fn lex(mut text: &str) -> Result<Vec<Token>, String> {
    let mut result = Vec::new();
    loop {
        text = text.trim_start();
        let Some(ch) = text.chars().next() else { break };
        // 新版脚本把数千项 Seed 表写成一行数组字面量，上限只防止异常输入。
        if result.len() >= 1 << 16 {
            return Err("表达式过长".into());
        }
        let (token, end) = if matches!(ch, '\'' | '"') {
            let (value, end) = quoted(text)?;
            (Token::Lit(Value::Text(value)), end)
        } else if ch.is_ascii_digit()
            || (ch == '.' && text.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
        {
            if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                let n = hex.bytes().take_while(u8::is_ascii_hexdigit).count();
                let value = u32::from_str_radix(&hex[..n], 16).map_err(|_| "无效十六进制整数")?;
                (Token::Lit(Value::Int(value as i32)), n + 2)
            } else {
                let mut end = text.bytes().take_while(u8::is_ascii_digit).count();
                let double = text.as_bytes().get(end) == Some(&b'.');
                if double {
                    end += 1 + text[end + 1..]
                        .bytes()
                        .take_while(u8::is_ascii_digit)
                        .count();
                }
                let exponent = matches!(text.as_bytes().get(end), Some(b'e' | b'E'));
                if exponent {
                    end += 1;
                    if matches!(text.as_bytes().get(end), Some(b'+' | b'-')) {
                        end += 1;
                    }
                    end += text[end..].bytes().take_while(u8::is_ascii_digit).count();
                }
                let part = &text[..end];
                let value = if double || exponent {
                    let v: f64 = part.parse().map_err(|_| "无效浮点数")?;
                    if !v.is_finite() {
                        return Err("浮点数超出范围".into());
                    }
                    Value::Double(v)
                } else {
                    Value::Int(part.parse::<u32>().map_err(|_| "整数超出范围")? as i32)
                };
                (Token::Lit(value), end)
            }
        } else if ch.is_alphabetic() || matches!(ch, '_' | '$' | '@') {
            let prefix = if text.starts_with("$$") {
                2
            } else if matches!(ch, '$' | '@') {
                1
            } else {
                0
            };
            let end = prefix
                + text[prefix..]
                    .find(|c| !name_char(c))
                    .unwrap_or(text.len() - prefix);
            let word = &text[..end];
            if prefix > 0 && !variable(word) {
                return Err("空变量名或标签名".into());
            }
            let token = match word.to_ascii_lowercase().as_str() {
                "true" => Token::Lit(Value::Bool(true)),
                "false" => Token::Lit(Value::Bool(false)),
                "and" | "or" | "not" | "in" => Token::Symbol(word.to_ascii_lowercase()),
                _ => Token::Name(word.to_owned()),
            };
            (token, end)
        } else {
            let (symbol, end) = if let Some(op) = ["<<", ">>", "<=", ">=", "==", "!=", "&&", "||"]
                .into_iter()
                .find(|op| text.starts_with(op))
            {
                (
                    match op {
                        "&&" => "and",
                        "||" => "or",
                        _ => op,
                    },
                    2,
                )
            } else if "+-*/\\%&|^~!<>(),[]:".contains(ch) {
                (if ch == '!' { "not" } else { &text[..1] }, 1)
            } else {
                return Err(format!("无效表达式字符 {ch:?}"));
            };
            (Token::Symbol(symbol.to_owned()), end)
        };
        result.push(token);
        text = &text[end..];
    }
    Ok(result)
}

struct Parser {
    tokens: std::vec::IntoIter<Token>,
}

impl Parser {
    fn symbol(&self) -> Option<&str> {
        match self.tokens.as_slice().first() {
            Some(Token::Symbol(s)) => Some(s),
            _ => None,
        }
    }
    fn take(&mut self, expected: &str) -> bool {
        if self.symbol() == Some(expected) {
            self.tokens.next();
            true
        } else {
            false
        }
    }
    fn require(&mut self, expected: &str) -> Result<(), String> {
        if self.take(expected) {
            Ok(())
        } else {
            Err(format!("缺少 {expected}"))
        }
    }
    fn list(&mut self, close: &str, depth: usize) -> Result<Vec<Expr>, String> {
        let mut values = Vec::new();
        if !self.take(close) {
            loop {
                values.push(self.expression(1, depth + 1)?);
                if self.take(close) {
                    break;
                }
                self.require(",")?;
            }
        }
        Ok(values)
    }
    fn expression(&mut self, min: u8, depth: usize) -> Result<Expr, String> {
        if depth > 64 {
            return Err("表达式嵌套过深".into());
        }
        let mut left = match self.tokens.next().ok_or("缺少表达式")? {
            Token::Lit(v) => Expr::Value(v),
            Token::Name(name) if self.take("(") => Expr::Call(name, self.list(")", depth)?),
            Token::Name(name) if variable(&name) => Expr::Read(name),
            Token::Name(name) => return Err(format!("未识别的表达式名称 {name}")),
            Token::Symbol(op) if matches!(op.as_str(), "-" | "+" | "~" | "not") => {
                Expr::Unary(op, Box::new(self.expression(6, depth + 1)?))
            }
            Token::Symbol(op) if op == "(" => {
                let expr = self.expression(1, depth + 1)?;
                self.require(")")?;
                expr
            }
            Token::Symbol(op) if op == "[" => Expr::Array(self.list("]", depth)?),
            _ => return Err("缺少表达式值".into()),
        };
        loop {
            if self.take("[") {
                let low = if self.symbol() == Some(":") {
                    None
                } else {
                    Some(Box::new(self.expression(1, depth + 1)?))
                };
                if self.take(":") {
                    let high = if self.symbol() == Some("]") {
                        None
                    } else {
                        Some(Box::new(self.expression(1, depth + 1)?))
                    };
                    left = Expr::Slice(Box::new(left), low, high);
                } else {
                    left = Expr::Index(Box::new(left), low.expect("非切片含索引"));
                }
                self.require("]")?;
                continue;
            }
            let Some(op) = self.symbol() else { break };
            let precedence = match op {
                "or" => 1,
                "and" => 2,
                "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" => 3,
                "+" | "-" | "|" | "^" => 4,
                "*" | "/" | "\\" | "%" | "&" | "<<" | ">>" => 5,
                _ => break,
            };
            if precedence < min {
                break;
            }
            let op = op.to_owned();
            self.tokens.next();
            let right = self.expression(precedence + 1, depth + 1)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }
}

pub(crate) fn parse(text: &str) -> Result<Expr, String> {
    let mut parser = Parser {
        tokens: lex(text)?.into_iter(),
    };
    let value = parser.expression(1, 0)?;
    if !parser.tokens.as_slice().is_empty() {
        return Err("表达式后有多余内容".into());
    }
    Ok(value)
}

/// 分隔引号及括号之外的字段，保留每一项的原始内容。
pub(crate) fn split(text: &str, separator: char) -> Vec<&str> {
    let mut depth = 0i32;
    let mut quote = None;
    let mut escape = false;
    let mut start = 0;
    let mut fields = Vec::new();
    for (i, ch) in text.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match quote {
            Some(q) if q == ch => quote = None,
            Some(_) if ch == '\\' => escape = true,
            Some(_) => {}
            None if ch == separator && depth == 0 => {
                fields.push(text[start..i].trim());
                start = i + ch.len_utf8();
            }
            None if matches!(ch, '\'' | '"') => quote = Some(ch),
            None if matches!(ch, '(' | '[') => depth += 1,
            None if matches!(ch, ')' | ']') => depth -= 1,
            None => {}
        }
    }
    fields.push(text[start..].trim());
    fields
}

pub(crate) fn unary(op: &str, value: Value) -> Result<Value, String> {
    match op {
        "not" => Ok(Value::Bool(!value.truth())),
        "-" if matches!(value, Value::Double(_)) => Ok(Value::Double(-value.number()?)),
        "-" => Ok(Value::Int(value.int()?.wrapping_neg())),
        "+" => {
            value.number()?;
            Ok(value)
        }
        "~" => Ok(Value::Int(!value.int()?)),
        _ => unreachable!(),
    }
}

pub(crate) fn binary(op: &str, left: Value, right: Value) -> Result<Value, String> {
    match op {
        // 成员判断：文本按子串，数组按同类型元素相等。
        "in" => {
            return match (&left, &right) {
                (Value::Text(a), Value::Text(b)) => Ok(Value::Bool(b.contains(a.as_str()))),
                (_, Value::Array(items)) => Ok(Value::Bool(items.iter().any(|item| {
                    std::mem::discriminant(item) == std::mem::discriminant(&left) && *item == left
                }))),
                _ => Err("IN 需要字符串或同类型数组".into()),
            };
        }
        "==" => return Ok(Value::Bool(left == right)),
        "!=" => return Ok(Value::Bool(left != right)),
        "+" => match (&left, &right) {
            (Value::Text(a), Value::Text(b)) => return Ok(Value::Text(format!("{a}{b}"))),
            (Value::Array(a), Value::Array(b)) => {
                return Ok(Value::Array(a.iter().chain(b).cloned().collect()));
            }
            _ => {}
        },
        "&" if matches!(left, Value::Text(_)) || matches!(right, Value::Text(_)) => {
            return Ok(Value::Text(format!("{left}{right}")));
        }
        "<" | "<=" | ">" | ">=" => {
            let cmp = match (&left, &right) {
                (Value::Text(a), Value::Text(b)) => Some(a.cmp(b)),
                _ => left.number()?.partial_cmp(&right.number()?),
            };
            return Ok(Value::Bool(cmp.is_some_and(|cmp| match op {
                "<" => cmp.is_lt(),
                "<=" => cmp.is_le(),
                ">" => cmp.is_gt(),
                _ => cmp.is_ge(),
            })));
        }
        _ => {}
    }
    if matches!(op, "+" | "-" | "*" | "/")
        && (matches!(left, Value::Double(_)) || matches!(right, Value::Double(_)))
    {
        let (a, b) = (left.number()?, right.number()?);
        if op == "/" && b == 0.0 {
            return Err("除数不能为 0".into());
        }
        return Ok(Value::Double(match op {
            "+" => a + b,
            "-" => a - b,
            "*" => a * b,
            _ => a / b,
        }));
    }
    let (a, b) = (left.int()?, right.int()?);
    if matches!(op, "/" | "\\" | "%") && b == 0 {
        return Err("除数不能为 0".into());
    }
    Ok(Value::Int(match op {
        "+" => a.wrapping_add(b),
        "-" => a.wrapping_sub(b),
        "*" => a.wrapping_mul(b),
        "/" => a.wrapping_div(b),
        "\\" => (f64::from(a) / f64::from(b)).round() as i64 as i32,
        "%" => a.wrapping_rem(b),
        "&" => a & b,
        "|" => a | b,
        "^" => a ^ b,
        "<<" => a.wrapping_shl(b as u32),
        ">>" => a.wrapping_shr(b as u32),
        _ => unreachable!(),
    }))
}
