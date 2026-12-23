//! 与 Python `json` 模块逐字节一致的 JSON 读写。
//!
//! `scraper-raw` 要等于 `json.dumps(raw, ensure_ascii=False)`，因此对象保持插入顺序，
//! 整数与浮点数保持上游写法。

use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn object<const N: usize>(pairs: [(&str, Json); N]) -> Self {
        Json::Object(
            pairs
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    pub fn str(text: impl Into<String>) -> Self {
        Json::String(text.into())
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// `d.get(key)`：缺键与 `null` 都是 `Null`。
    pub fn field(&self, key: &str) -> Json {
        self.get(key).cloned().unwrap_or(Json::Null)
    }

    /// `d.get(key, "")`：只有缺键才用空串，显式 `null` 保留。
    pub fn text_field(&self, key: &str) -> Json {
        self.get(key).cloned().unwrap_or_else(|| Json::str(""))
    }

    /// `d.get(key)` 为真值时返回它。
    pub fn truthy(&self, key: &str) -> Option<&Json> {
        self.get(key).filter(|value| value.is_truthy())
    }

    /// 非空字符串字段。
    pub fn non_empty_str(&self, key: &str) -> Option<&str> {
        self.get(key)
            .and_then(Json::as_str)
            .filter(|text| !text.is_empty())
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Json::Null => false,
            Json::Bool(flag) => *flag,
            Json::Int(number) => *number != 0,
            Json::Float(number) => *number != 0.0,
            Json::String(text) => !text.is_empty(),
            Json::Array(items) => !items.is_empty(),
            Json::Object(pairs) => !pairs.is_empty(),
        }
    }

    /// 宿主把这三种载荷当作“删除缓存行”。
    pub fn is_empty_payload(&self) -> bool {
        match self {
            Json::Null => true,
            Json::Array(items) => items.is_empty(),
            Json::Object(pairs) => pairs.is_empty(),
            _ => false,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(number) => Some(*number),
            Json::Float(number) if number.fract() == 0.0 => Some(*number as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Int(number) => Some(*number as f64),
            Json::Float(number) => Some(*number),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Python 的 `str(value)`，只覆盖标量。
    pub fn py_str(&self) -> String {
        match self {
            Json::Null => "None".to_string(),
            Json::Bool(true) => "True".to_string(),
            Json::Bool(false) => "False".to_string(),
            Json::String(text) => text.clone(),
            other => other.dumps(),
        }
    }

    /// `json.dumps(value, ensure_ascii=False)`。
    pub fn dumps(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
            Json::Int(number) => {
                let _ = write!(out, "{number}");
            }
            Json::Float(number) => write_float(out, *number),
            Json::String(text) => write_string(out, text),
            Json::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Json::Object(pairs) => {
                out.push('{');
                for (index, (key, item)) in pairs.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    write_string(out, key);
                    out.push_str(": ");
                    item.write(out);
                }
                out.push('}');
            }
        }
    }
}

impl From<Option<String>> for Json {
    fn from(value: Option<String>) -> Self {
        value.map_or(Json::Null, Json::String)
    }
}

/// CPython `repr(float)`：最短可还原的数字，指数在 `[-4, 16)` 内用定点写法。
fn write_float(out: &mut String, number: f64) {
    if number.is_nan() {
        out.push_str("NaN");
        return;
    }
    if number.is_infinite() {
        out.push_str(if number > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        });
        return;
    }
    let scientific = format!("{number:e}");
    let exponent: i32 = scientific
        .split_once('e')
        .and_then(|(_, exponent)| exponent.parse().ok())
        .unwrap_or(0);
    if (-4..16).contains(&exponent) {
        let fixed = format!("{number}");
        out.push_str(&fixed);
        if !fixed.contains('.') {
            out.push_str(".0");
        }
        return;
    }
    let (mantissa, _) = scientific.split_once('e').unwrap_or((&scientific, ""));
    let sign = if exponent < 0 { '-' } else { '+' };
    let _ = write!(out, "{mantissa}e{sign}{:02}", exponent.unsigned_abs());
}

fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// `json.loads(text)`；失败时返回出错的字节位置。
pub fn parse(text: &str) -> Result<Json, String> {
    let mut parser = Parser { text, index: 0 };
    let value = parser.value(0)?;
    parser.skip_whitespace();
    if parser.index != text.len() {
        return Err(parser.error("多余内容"));
    }
    Ok(value)
}

/// 防止恶意嵌套耗尽 Wasm 栈；CPython 也有类似的递归上限。
const MAX_DEPTH: usize = 200;

struct Parser<'a> {
    text: &'a str,
    index: usize,
}

impl Parser<'_> {
    fn error(&self, reason: &str) -> String {
        format!("JSON 解析失败：{reason}（字节 {}）", self.index)
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.index).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.index += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        if found {
            self.index += 1;
        }
        found
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return Err(self.error("嵌套过深"));
        }
        self.skip_whitespace();
        for (literal, value) in [
            ("null", Json::Null),
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
            ("NaN", Json::Float(f64::NAN)),
            ("Infinity", Json::Float(f64::INFINITY)),
            ("-Infinity", Json::Float(f64::NEG_INFINITY)),
        ] {
            if self.text[self.index..].starts_with(literal) {
                self.index += literal.len();
                return Ok(value);
            }
        }
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string().map(Json::String),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.error("意外字符")),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, String> {
        self.index += 1;
        let mut pairs: Vec<(String, Json)> = Vec::new();
        self.skip_whitespace();
        if self.eat(b'}') {
            return Ok(Json::Object(pairs));
        }
        loop {
            self.skip_whitespace();
            let key = self.string()?;
            self.skip_whitespace();
            if !self.eat(b':') {
                return Err(self.error("缺少冒号"));
            }
            let value = self.value(depth + 1)?;
            // 重复键：Python 保留首次出现的位置和最后一次的值。
            match pairs.iter_mut().find(|(name, _)| *name == key) {
                Some(existing) => existing.1 = value,
                None => pairs.push((key, value)),
            }
            self.skip_whitespace();
            if self.eat(b'}') {
                return Ok(Json::Object(pairs));
            }
            if !self.eat(b',') {
                return Err(self.error("对象未结束"));
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, String> {
        self.index += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.eat(b']') {
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.skip_whitespace();
            if self.eat(b']') {
                return Ok(Json::Array(items));
            }
            if !self.eat(b',') {
                return Err(self.error("数组未结束"));
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if !self.eat(b'"') {
            return Err(self.error("缺少引号"));
        }
        let mut out = String::new();
        loop {
            let Some(ch) = self.text[self.index..].chars().next() else {
                return Err(self.error("字符串未结束"));
            };
            self.index += ch.len_utf8();
            match ch {
                '"' => return Ok(out),
                '\\' => out.push(self.escape()?),
                ch if (ch as u32) < 0x20 => return Err(self.error("未转义的控制字符")),
                ch => out.push(ch),
            }
        }
    }

    fn escape(&mut self) -> Result<char, String> {
        let escape = self.peek();
        self.index += 1;
        Ok(match escape {
            Some(b'"') => '"',
            Some(b'\\') => '\\',
            Some(b'/') => '/',
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => {
                let high = self.hex4()?;
                let rest = self.index;
                if (0xD800..0xDC00).contains(&high) && self.text[rest..].starts_with("\\u") {
                    self.index += 2;
                    let low = self.hex4()?;
                    if (0xDC00..0xE000).contains(&low) {
                        let code = 0x1_0000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                        return Ok(char::from_u32(code).unwrap_or('\u{FFFD}'));
                    }
                    self.index = rest;
                }
                // 孤立代理项无法放进 Rust 字符串。
                char::from_u32(high).unwrap_or('\u{FFFD}')
            }
            _ => return Err(self.error("无效转义")),
        })
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let digits = self
            .text
            .get(self.index..self.index + 4)
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let code = digits.and_then(|digits| u32::from_str_radix(digits, 16).ok());
        self.index += 4;
        code.ok_or_else(|| self.error("无效转义"))
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.index;
        while matches!(
            self.peek(),
            Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        ) {
            self.index += 1;
        }
        let token = &self.text[start..self.index];
        if let Ok(number) = token.parse::<i64>() {
            return Ok(Json::Int(number));
        }
        token
            .parse::<f64>()
            .map(Json::Float)
            .map_err(|_| self.error("无效数字"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_order_round_trip() {
        for text in [
            r#"{"b": 1, "a": [1.0, -0.0, 8.26], "c": {"z": null, "y": true}}"#,
            r#"[1e+16, 1.5e+300, 1e-05, 0.0001, 1000000000000000.0, 1.2345678901234568e+16]"#,
            r#""a/b\"c\\d\u0000\u001f\n中 ""#,
        ] {
            assert_eq!(parse(text).expect(text).dumps(), text);
        }
    }

    #[test]
    fn duplicate_keys_keep_first_position_and_last_value() {
        let value = parse(r#"{"b": 1, "a": 2, "b": 3}"#).expect("parse");
        assert_eq!(value.dumps(), r#"{"b": 3, "a": 2}"#);
    }

    #[test]
    fn escapes_decode() {
        assert_eq!(parse(r#""\ud83d\ude00\u00e9\/""#), Ok(Json::str("😀é/")));
        assert_eq!(parse(r#""\ud83dx""#), Ok(Json::str("\u{FFFD}x")));
    }

    #[test]
    fn malformed_input_is_rejected() {
        for text in [
            "",
            "{",
            r#"{"a" 1}"#,
            "1 2",
            r#""open"#,
            r#""\u12"#,
            "[1,]",
            "01x",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        assert!(parse(&"[".repeat(100_000)).is_err());
    }
}
