//! Небольшой разборщик JSON (без зависимостей): для проверки .glb и SoundbanksInfo.json.

#[derive(Debug, Clone)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, k: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().find(|(kk, _)| kk == k).map(|(_, x)| x),
            _ => None,
        }
    }
    pub fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(v) => v,
            _ => &[],
        }
    }
    pub fn num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn usize_of(&self, k: &str) -> Option<usize> {
        self.get(k)?.num().filter(|n| *n >= 0.0 && n.fract() == 0.0).map(|n| n as usize)
    }
    pub fn floats(&self, k: &str) -> Option<Vec<f32>> {
        let a = self.get(k)?.arr();
        a.iter().map(|x| x.num().map(|n| n as f32)).collect()
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }
    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("JSON: {what} на позиции {}", self.i))
    }
    fn value(&mut self) -> Result<Json, String> {
        self.ws();
        match self.s.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut v = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(v));
                }
                loop {
                    self.ws();
                    let Json::Str(k) = self.value()? else { return self.err("ожидался ключ") };
                    self.ws();
                    if self.s.get(self.i) != Some(&b':') {
                        return self.err("ожидалось «:»");
                    }
                    self.i += 1;
                    let x = self.value()?;
                    if v.len() < 64 && v.iter().any(|(kk, _): &(String, Json)| kk == &k) {
                        return self.err(&format!("повтор ключа «{k}»"));
                    }
                    v.push((k, x));
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Json::Obj(v));
                        }
                        _ => return self.err("ожидалось «,» или «}»"),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut v = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(v));
                }
                loop {
                    v.push(self.value()?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Json::Arr(v));
                        }
                        _ => return self.err("ожидалось «,» или «]»"),
                    }
                }
            }
            Some(b'"') => {
                self.i += 1;
                let mut out = String::new();
                loop {
                    match self.s.get(self.i) {
                        None => return self.err("незакрытая строка"),
                        Some(b'"') => {
                            self.i += 1;
                            return Ok(Json::Str(out));
                        }
                        Some(b'\\') => {
                            let c = *self.s.get(self.i + 1).ok_or("JSON: обрыв")?;
                            self.i += 2;
                            match c {
                                b'"' => out.push('"'),
                                b'\\' => out.push('\\'),
                                b'/' => out.push('/'),
                                b'n' => out.push('\n'),
                                b'r' => out.push('\r'),
                                b't' => out.push('\t'),
                                b'b' => out.push('\u{8}'),
                                b'f' => out.push('\u{c}'),
                                b'u' => {
                                    let h = std::str::from_utf8(self.s.get(self.i..self.i + 4).ok_or("JSON: обрыв")?).map_err(|e| e.to_string())?;
                                    let code = u32::from_str_radix(h, 16).map_err(|e| e.to_string())?;
                                    out.push(char::from_u32(code).unwrap_or('?'));
                                    self.i += 4;
                                }
                                _ => return self.err("неверная escape-последовательность"),
                            }
                        }
                        Some(&b) if b < 0x20 => return self.err("управляющий символ в строке"),
                        Some(_) => {
                            // Кусок без кавычек и экранирования — одним блоком UTF-8.
                            let st = self.i;
                            while self.i < self.s.len() && !matches!(self.s[self.i], b'"' | b'\\' | 0..=0x1F) {
                                self.i += 1;
                            }
                            let chunk = std::str::from_utf8(&self.s[st..self.i]).map_err(|_| format!("JSON: не UTF-8 на позиции {st}"))?;
                            out.push_str(chunk);
                        }
                    }
                }
            }
            Some(b't') if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(Json::Bool(true))
            }
            Some(b'f') if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(Json::Bool(false))
            }
            Some(b'n') if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(Json::Null)
            }
            Some(c) if *c == b'-' || c.is_ascii_digit() => {
                let st = self.i;
                self.i += 1;
                while self.i < self.s.len() && matches!(self.s[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                    self.i += 1;
                }
                let t = std::str::from_utf8(&self.s[st..self.i]).unwrap();
                t.parse::<f64>().map(Json::Num).map_err(|_| format!("JSON: число «{t}»"))
            }
            _ => self.err("неожиданный символ"),
        }
    }
}

/// Разобрать JSON целиком (UTF-8).
pub fn parse(s: &[u8]) -> Result<Json, String> {
    let mut p = Parser { s, i: 0 };
    let v = p.value()?;
    p.ws();
    if p.i != s.len() {
        return p.err("лишние данные после JSON");
    }
    Ok(v)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_values_and_utf8() {
        let j = parse("{\"a\": [1, 2.5, -3e2, true, false, null], \"имя\": \"танк \\\"Т-34\\\" \\u0041\\n\", \"o\": {}}".as_bytes()).unwrap();
        assert_eq!(j.floats("a"), None); // есть не только числа
        let a = j.get("a").unwrap().arr();
        assert_eq!(a.len(), 6);
        assert_eq!(a[2].num(), Some(-300.0));
        assert_eq!(j.get("имя").unwrap().str(), Some("танк \"Т-34\" A\n"));
        assert!(matches!(j.get("o"), Some(Json::Obj(v)) if v.is_empty()));
    }

    #[test]
    fn rejects_broken_json() {
        assert!(parse(b"{\"a\": 1,}").is_err());
        assert!(parse(b"[1 2]").is_err());
        assert!(parse(b"\"open").is_err());
        assert!(parse(b"{} x").is_err());
        assert!(parse(b"{\"a\":1,\"a\":2}").is_err());
    }

    #[test]
    fn long_strings_are_linear() {
        // 4 МБ строки: квадратичный разбор занял бы минуты.
        let mut s = String::from("[\"");
        s.push_str(&"ж".repeat(2_000_000));
        s.push_str("\"]");
        let t = std::time::Instant::now();
        let j = parse(s.as_bytes()).unwrap();
        assert_eq!(j.arr()[0].str().map(|x| x.chars().count()), Some(2_000_000));
        assert!(t.elapsed().as_secs_f64() < 5.0);
    }
}