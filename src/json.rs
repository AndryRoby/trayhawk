// A small JSON reader and writer without crates (lines of Claude Code transcripts, settings, limit files). Nesting depth limited.
#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

static NULL: J = J::Null;

impl J {
    pub fn get(&self, k: &str) -> &J {
        match self {
            J::Obj(v) => v.iter().find(|(a, _)| a == k).map(|(_, b)| b).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
    pub fn s(&self) -> Option<&str> {
        match self {
            J::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn arr(&self) -> &[J] {
        match self {
            J::Arr(v) => v,
            _ => &[],
        }
    }
    pub fn is_true(&self) -> bool {
        matches!(self, J::Bool(true))
    }
    pub fn n(&self) -> Option<f64> {
        match self {
            J::Num(n) => Some(*n),
            _ => None,
        }
    }
    /// A whole number (no fraction, within the exact range of f64).
    pub fn as_i64(&self) -> Option<i64> {
        const EXACT: f64 = 9_007_199_254_740_992.0;
        self.n().filter(|n| n.fract() == 0.0 && n.abs() <= EXACT).map(|n| n as i64)
    }
    /// A whole number that is not negative.
    pub fn as_u64(&self) -> Option<u64> {
        self.as_i64().and_then(|n| u64::try_from(n).ok())
    }
}

/// Text without a leading UTF-8 byte order mark.
pub fn strip_bom(t: &str) -> &str {
    t.strip_prefix('\u{feff}').unwrap_or(t)
}

/// Writes a value as compact JSON. Whole numbers are written without a fraction; NaN and infinity become null.
pub fn write(v: &J) -> String {
    let mut out = String::new();
    write_into(v, &mut out);
    out
}

fn write_into(v: &J, out: &mut String) {
    match v {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Num(n) if !n.is_finite() => out.push_str("null"),
        J::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => out.push_str(&format!("{}", *n as i64)),
        J::Num(n) => out.push_str(&format!("{n}")),
        J::Str(s) => write_string(s, out),
        J::Arr(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_into(x, out);
            }
            out.push(']');
        }
        J::Obj(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, out);
                out.push(':');
                write_into(x, out);
            }
            out.push('}');
        }
    }
}

/// Writes a value like JavaScript's JSON.stringify(v, null, unit): one member or item per line, "key": value.
/// `level` is the indentation of the line the value starts on (its closing bracket goes there); `nl` is "\n" or "\r\n".
pub fn write_pretty(v: &J, unit: &str, level: usize, nl: &str) -> String {
    let mut out = String::new();
    pretty_into(v, unit, level, nl, &mut out);
    out
}

fn pretty_into(v: &J, unit: &str, level: usize, nl: &str, out: &mut String) {
    let indent = |out: &mut String, n: usize| (0..n).for_each(|_| out.push_str(unit));
    match v {
        J::Arr(a) if !a.is_empty() => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                out.push_str(if i > 0 { "," } else { "" });
                out.push_str(nl);
                indent(out, level + 1);
                pretty_into(x, unit, level + 1, nl, out);
            }
            out.push_str(nl);
            indent(out, level);
            out.push(']');
        }
        J::Obj(o) if !o.is_empty() => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                out.push_str(if i > 0 { "," } else { "" });
                out.push_str(nl);
                indent(out, level + 1);
                write_string(k, out);
                out.push_str(": ");
                pretty_into(x, unit, level + 1, nl, out);
            }
            out.push_str(nl);
            indent(out, level);
            out.push('}');
        }
        _ => write_into(v, out),
    }
}

/// Appends a JSON string literal (with quotes) to `out`.
pub fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn parse(t: &str) -> Option<J> {
    let mut p = Parser { b: t.as_bytes(), i: 0, depth: 0 };
    let v = p.value()?;
    p.skip_ws();
    (p.i == p.b.len()).then_some(v)
}

/// A byte range of the text (end exclusive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// A member of an object: its key, where the key's opening quote is, and the range of its value.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub key: String,
    pub key_start: usize,
    pub value: Span,
}

/// The range of the value starting at `at` (white space before it is skipped). Values are skipped without building them.
pub fn value_span(t: &str, at: usize) -> Option<Span> {
    let mut p = Parser { b: t.as_bytes(), i: at, depth: 0 };
    p.skip_ws();
    let start = p.i;
    p.skip_value()?;
    Some(Span { start, end: p.i })
}

/// Members of the object whose '{' is at `open`, and the index of its '}'.
pub fn object_members(t: &str, open: usize) -> Option<(Vec<Member>, usize)> {
    let mut p = Parser { b: t.as_bytes(), i: open, depth: 0 };
    if p.b.get(open) != Some(&b'{') {
        return None;
    }
    p.i += 1;
    let mut v = Vec::new();
    p.skip_ws();
    if p.b.get(p.i) == Some(&b'}') {
        return Some((v, p.i));
    }
    loop {
        p.skip_ws();
        if p.b.get(p.i) != Some(&b'"') {
            return None;
        }
        let key_start = p.i;
        let key = p.string()?;
        p.skip_ws();
        if p.b.get(p.i) != Some(&b':') {
            return None;
        }
        p.i += 1;
        p.skip_ws();
        let start = p.i;
        p.skip_value()?;
        v.push(Member { key, key_start, value: Span { start, end: p.i } });
        p.skip_ws();
        match p.b.get(p.i)? {
            b',' => p.i += 1,
            b'}' => return Some((v, p.i)),
            _ => return None,
        }
    }
}

/// Items of the array whose '[' is at `open`, and the index of its ']'.
pub fn array_items(t: &str, open: usize) -> Option<(Vec<Span>, usize)> {
    let mut p = Parser { b: t.as_bytes(), i: open, depth: 0 };
    if p.b.get(open) != Some(&b'[') {
        return None;
    }
    p.i += 1;
    let mut v = Vec::new();
    p.skip_ws();
    if p.b.get(p.i) == Some(&b']') {
        return Some((v, p.i));
    }
    loop {
        p.skip_ws();
        let start = p.i;
        p.skip_value()?;
        v.push(Span { start, end: p.i });
        p.skip_ws();
        match p.b.get(p.i)? {
            b',' => p.i += 1,
            b']' => return Some((v, p.i)),
            _ => return None,
        }
    }
}

/// String values of the given keys on the top level of an object (None = missing or not a string). Other values,
/// however big, are skipped without being built. The whole text must be one object, otherwise all are None.
pub fn top_level_strings(t: &str, keys: &[&str]) -> Vec<Option<String>> {
    let mut out = vec![None; keys.len()];
    let start = t.len() - t.trim_start().len();
    let Some((members, close)) = object_members(t, start) else { return out };
    if !t[close + 1..].trim().is_empty() {
        return out;
    }
    for m in members {
        if let Some(i) = keys.iter().position(|k| *k == m.key) {
            if t.as_bytes()[m.value.start] == b'"' {
                let mut p = Parser { b: t.as_bytes(), i: m.value.start, depth: 0 };
                out[i] = p.string();
            }
        }
    }
    out
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
    depth: u32,
}

impl Parser<'_> {
    /// Moves past one value with the same rules as `value`, without building it.
    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match *self.b.get(self.i)? {
            open @ (b'{' | b'[') => {
                self.depth += 1;
                if self.depth > 128 {
                    return None;
                }
                let close = if open == b'{' { b'}' } else { b']' };
                self.i += 1;
                self.skip_ws();
                if self.b.get(self.i) == Some(&close) {
                    self.i += 1;
                    self.depth -= 1;
                    return Some(());
                }
                loop {
                    self.skip_ws();
                    if open == b'{' {
                        if self.b.get(self.i) != Some(&b'"') {
                            return None;
                        }
                        self.skip_string()?;
                        self.skip_ws();
                        if self.b.get(self.i) != Some(&b':') {
                            return None;
                        }
                        self.i += 1;
                    }
                    self.skip_value()?;
                    self.skip_ws();
                    match *self.b.get(self.i)? {
                        b',' => self.i += 1,
                        c if c == close => {
                            self.i += 1;
                            self.depth -= 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'"' => self.skip_string(),
            b't' => self.literal(b"true", J::Null).map(|_| ()),
            b'f' => self.literal(b"false", J::Null).map(|_| ()),
            b'n' => self.literal(b"null", J::Null).map(|_| ()),
            _ => self.number().map(|_| ()),
        }
    }

    /// Moves past a string; escapes are checked like in `string` (the text is a &str, so it is UTF-8 already).
    fn skip_string(&mut self) -> Option<()> {
        self.i += 1;
        loop {
            while self.i < self.b.len() && self.b[self.i] != b'"' && self.b[self.i] != b'\\' {
                self.i += 1;
            }
            match *self.b.get(self.i)? {
                b'"' => {
                    self.i += 1;
                    return Some(());
                }
                _ => {
                    self.i += 1;
                    match *self.b.get(self.i)? {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.i += 1,
                        b'u' => {
                            self.i += 1;
                            self.hex4()?;
                        }
                        _ => return None,
                    }
                }
            }
        }
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn value(&mut self) -> Option<J> {
        self.skip_ws();
        let c = *self.b.get(self.i)?;
        match c {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(J::Str),
            b't' => self.literal(b"true", J::Bool(true)),
            b'f' => self.literal(b"false", J::Bool(false)),
            b'n' => self.literal(b"null", J::Null),
            _ => self.number(),
        }
    }

    fn literal(&mut self, s: &[u8], v: J) -> Option<J> {
        if self.b[self.i..].starts_with(s) {
            self.i += s.len();
            Some(v)
        } else {
            None
        }
    }

    fn number(&mut self) -> Option<J> {
        let start = self.i;
        while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
            self.i += 1;
        }
        std::str::from_utf8(&self.b[start..self.i]).ok()?.parse().ok().map(J::Num)
    }

    fn object(&mut self) -> Option<J> {
        self.depth += 1;
        if self.depth > 128 {
            return None;
        }
        self.i += 1;
        let mut v = Vec::new();
        self.skip_ws();
        if self.b.get(self.i) == Some(&b'}') {
            self.i += 1;
            self.depth -= 1;
            return Some(J::Obj(v));
        }
        loop {
            self.skip_ws();
            if self.b.get(self.i) != Some(&b'"') {
                return None;
            }
            let k = self.string()?;
            self.skip_ws();
            if self.b.get(self.i) != Some(&b':') {
                return None;
            }
            self.i += 1;
            let h = self.value()?;
            v.push((k, h));
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    self.depth -= 1;
                    return Some(J::Obj(v));
                }
                _ => return None,
            }
        }
    }

    fn array(&mut self) -> Option<J> {
        self.depth += 1;
        if self.depth > 128 {
            return None;
        }
        self.i += 1;
        let mut v = Vec::new();
        self.skip_ws();
        if self.b.get(self.i) == Some(&b']') {
            self.i += 1;
            self.depth -= 1;
            return Some(J::Arr(v));
        }
        loop {
            v.push(self.value()?);
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    self.depth -= 1;
                    return Some(J::Arr(v));
                }
                _ => return None,
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let s = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
        self.i += 4;
        u32::from_str_radix(s, 16).ok()
    }

    fn string(&mut self) -> Option<String> {
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let start = self.i;
            while self.i < self.b.len() && self.b[self.i] != b'"' && self.b[self.i] != b'\\' {
                self.i += 1;
            }
            out.extend_from_slice(&self.b[start..self.i]);
            match self.b.get(self.i)? {
                b'"' => {
                    self.i += 1;
                    return String::from_utf8(out).ok();
                }
                _ => {
                    self.i += 1;
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let a = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&a) && self.b.get(self.i..self.i + 2) == Some(b"\\u") {
                                self.i += 2;
                                let b = self.hex4()?;
                                if (0xDC00..0xE000).contains(&b) {
                                    0x10000 + ((a - 0xD800) << 10) + (b - 0xDC00)
                                } else {
                                    0xFFFD
                                }
                            } else {
                                a
                            };
                            char::from_u32(code).unwrap_or('\u{FFFD}')
                        }
                        _ => return None,
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic() {
        let v = parse(r#"{"a":[1,2.5,-3e2],"b":{"c":"x\"y\\zñ😀"},"d":true,"e":null}"#).unwrap();
        assert_eq!(v.get("a").arr().len(), 3);
        assert_eq!(v.get("b").get("c").s(), Some("x\"y\\zñ😀"));
        assert!(v.get("d").is_true());
        assert_eq!(v.get("missing"), &J::Null);
        assert!(parse(r#"{"a":1"#).is_none(), "an incomplete line is not accepted");
        assert!(parse("[1,2] x").is_none());
        let deep = "[".repeat(500) + &"]".repeat(500);
        assert!(parse(&deep).is_none(), "too deep nesting does not crash");
    }

    #[test]
    fn writer_round_trip_and_numbers() {
        let v = J::Obj(vec![
            ("path".into(), J::Str("C:\\Users\\Alice\\.claude".into())),
            ("quote".into(), J::Str("a \"b\"\n\tc\u{1}ñ😀".into())),
            ("n".into(), J::Num(1_796_667_877.0)),
            ("f".into(), J::Num(23.5)),
            ("neg".into(), J::Num(-0.01234)),
            ("bad".into(), J::Num(f64::NAN)),
            ("list".into(), J::Arr(vec![J::Bool(true), J::Null, J::Arr(vec![])])),
            ("empty".into(), J::Obj(vec![])),
        ]);
        let t = write(&v);
        assert!(t.contains(r#""path":"C:\\Users\\Alice\\.claude""#), "{t}");
        assert!(t.contains(r#""n":1796667877,"#), "{t}");
        assert!(t.contains(r#""f":23.5,"#));
        assert!(t.contains(r#""bad":null"#));
        assert!(t.contains("\\u0001"));
        let back = parse(&t).unwrap();
        assert_eq!(back.get("quote").s(), Some("a \"b\"\n\tc\u{1}ñ😀"));
        assert_eq!(back.get("neg").n(), Some(-0.01234));
        assert_eq!(back.get("n").as_i64(), Some(1_796_667_877));
        assert_eq!(back.get("bad"), &J::Null);
        assert_eq!(write(&back.get("list").clone()), "[true,null,[]]");
        assert_eq!(back.get("f").as_i64(), None, "a fraction is not a whole number");
        assert_eq!(J::Num(-3.0).as_i64(), Some(-3));
        assert_eq!(J::Num(-3.0).as_u64(), None);
        assert_eq!(J::Num(7.0).as_u64(), Some(7));
        assert_eq!(J::Str("7".into()).as_i64(), None);
        assert_eq!(strip_bom("\u{feff}{}"), "{}");
        assert_eq!(strip_bom("{}"), "{}");
    }

    #[test]
    fn spans_of_members_and_items() {
        let t = "{ \"a\" : {\"x\":[1, {\"y\":\"q\\\"}\"}]} ,\n  \"b\\u00e9\": \"s\\\"}\",\"c\":-1.5e3, \"d\":[], \"e\":{} }";
        let (m, close) = object_members(t, 0).unwrap();
        assert_eq!(close, t.len() - 1);
        let keys: Vec<&str> = m.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(keys, ["a", "b\u{e9}", "c", "d", "e"]);
        let text = |s: Span| &t[s.start..s.end];
        assert_eq!(text(m[0].value), "{\"x\":[1, {\"y\":\"q\\\"}\"}]}");
        assert_eq!(&t[m[1].key_start..m[1].key_start + 9], "\"b\\u00e9\"");
        assert_eq!(text(m[1].value), "\"s\\\"}\"");
        assert_eq!(text(m[2].value), "-1.5e3");
        assert_eq!(text(m[3].value), "[]");
        assert_eq!(text(m[4].value), "{}");
        // the inner object and array
        let (inner, _) = object_members(t, m[0].value.start).unwrap();
        let (items, end) = array_items(t, inner[0].value.start).unwrap();
        assert_eq!(items.iter().map(|s| text(*s)).collect::<Vec<_>>(), ["1", "{\"y\":\"q\\\"}\"}"]);
        assert_eq!(&t[end..=end], "]");
        assert_eq!(array_items(t, m[3].value.start).unwrap().0, vec![]);
        assert_eq!(object_members(t, m[4].value.start).unwrap().0, vec![]);
        assert_eq!(value_span("  [1,2] x", 0), Some(Span { start: 2, end: 7 }));
        // broken input and the wrong opening character
        assert!(object_members("{\"a\":1,}", 0).is_none());
        assert!(object_members("{\"a\" 1}", 0).is_none());
        assert!(array_items("[1,", 0).is_none());
        assert!(object_members("[1]", 0).is_none());
        let deep = "[".repeat(500) + &"]".repeat(500);
        assert!(value_span(&deep, 0).is_none());
    }

    #[test]
    fn top_level_strings_skips_big_values() {
        let big = "x\\\"".repeat(1_700_000);
        let t = format!(
            "\u{20}{{\"tool_input\":{{\"command\":\"{big}\"}},\"session_id\":\"abc-1\",\"n\":{{\"session_id\":\"inner\"}},\"hook_event_name\":\"Stop\",\"more\":[\"{big}\"],\"num\":5}}\n"
        );
        assert!(t.len() > 10_000_000);
        let v = top_level_strings(&t, &["session_id", "hook_event_name", "notification_type", "num"]);
        assert_eq!(v, vec![Some("abc-1".to_string()), Some("Stop".to_string()), None, None]);
        assert_eq!(top_level_strings("{\"a\":\"1\"} x", &["a"]), vec![None]);
        assert_eq!(top_level_strings("[\"a\"]", &["a"]), vec![None]);
        assert_eq!(top_level_strings("", &["a"]), vec![None]);
        assert_eq!(top_level_strings("{\"a\":\"\\u00e9\"}", &["a"]), vec![Some("\u{e9}".to_string())]);
    }

    #[test]
    fn write_pretty_like_js() {
        let v = parse(r#"{"a":1,"b":[true,{"c":"d"}],"e":{},"f":[],"g":{"h":null}}"#).unwrap();
        let expected =
            "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    {\n      \"c\": \"d\"\n    }\n  ],\n  \"e\": {},\n  \"f\": [],\n  \"g\": {\n    \"h\": null\n  }\n}";
        assert_eq!(write_pretty(&v, "  ", 0, "\n"), expected);
        assert_eq!(write_pretty(&J::Arr(vec![J::Num(1.0)]), "\t", 1, "\r\n"), "[\r\n\t\t1\r\n\t]");
        assert_eq!(write_pretty(&J::Str("x".into()), "  ", 3, "\n"), "\"x\"");
    }
}
