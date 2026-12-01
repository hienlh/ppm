//! The text Bun gives a body that is not JSON (`JSON Parse error: …`), so a refusal reads the same on both servers.
//! JavaScriptCore's literal parser, reduced to the cases that say something different; anything else is the generic line.

pub fn message(text: &str) -> String {
    format!("JSON Parse error: {}", Parser { b: text.as_bytes(), text, i: 0 }.run())
}

struct Parser<'a> {
    b: &'a [u8],
    text: &'a str,
    i: usize,
}

type Fail = Result<(), String>;

impl Parser<'_> {
    fn run(mut self) -> String {
        match self.value().and_then(|_| {
            self.blank();
            if self.i < self.b.len() { Err("Unable to parse JSON string".into()) } else { Ok(()) }
        }) {
            Ok(()) => "Unable to parse JSON string".into(),
            Err(m) => m,
        }
    }

    fn blank(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.blank();
        self.b.get(self.i).copied()
    }

    fn char_at(&self) -> char {
        self.text[self.i..].chars().next().unwrap_or('?')
    }

    fn value(&mut self) -> Fail {
        match self.peek() {
            None => Err("Unexpected EOF".into()),
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string(),
            Some(b'\'') => Err("Single quotes (') are not allowed in JSON".into()),
            Some(c @ (b'}' | b']' | b',' | b':')) => Err(format!("Unexpected token '{}'", c as char)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(c) if c.is_ascii_alphabetic() || c == b'_' || c == b'$' => {
                let start = self.i;
                while self.i < self.b.len() && (self.b[self.i].is_ascii_alphanumeric() || matches!(self.b[self.i], b'_' | b'$')) {
                    self.i += 1;
                }
                match &self.text[start..self.i] {
                    "true" | "false" | "null" => Ok(()),
                    word => Err(format!("Unexpected identifier \"{word}\"")),
                }
            }
            Some(_) => Err(format!("Unrecognized token '{}'", self.char_at())),
        }
    }

    fn object(&mut self) -> Fail {
        self.i += 1;
        let mut first = true;
        loop {
            match self.peek() {
                Some(b'}') if first => {
                    self.i += 1;
                    return Ok(());
                }
                Some(b'"') => self.string()?,
                Some(b'\'') => return Err("Single quotes (') are not allowed in JSON".into()),
                _ => return Err(if first { "Expected '}'" } else { "Property name must be a string literal" }.into()),
            }
            first = false;
            if self.peek() != Some(b':') {
                return Err("Expected ':' before value in object property definition".into());
            }
            self.i += 1;
            self.value()?;
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(());
                }
                _ => return Err("Expected '}'".into()),
            }
        }
    }

    fn array(&mut self) -> Fail {
        self.i += 1;
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(());
        }
        loop {
            self.value()?;
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(());
                }
                _ => return Err("Expected ']'".into()),
            }
        }
    }

    fn string(&mut self) -> Fail {
        self.i += 1;
        while self.i < self.b.len() {
            match self.b[self.i] {
                b'"' => {
                    self.i += 1;
                    return Ok(());
                }
                b'\\' => {
                    self.i += 1;
                    match self.b.get(self.i) {
                        None => return Err("Unterminated string".into()),
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => self.i += 1,
                        Some(b'u') => {
                            if self.b.len() < self.i + 5 || !self.b[self.i + 1..self.i + 5].iter().all(u8::is_ascii_hexdigit) {
                                return Err("Invalid unicode escape sequence".into());
                            }
                            self.i += 5;
                        }
                        Some(_) => return Err(format!("Invalid escape character {}", self.char_at())),
                    }
                }
                b if b < 0x20 => return Err("Invalid control character in string".into()),
                _ => self.i += 1,
            }
        }
        Err("Unterminated string".into())
    }

    fn number(&mut self) -> Fail {
        if self.b[self.i] == b'-' {
            self.i += 1;
            if !self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
                return Err("Invalid number".into());
            }
        }
        if self.b[self.i] == b'0' {
            self.i += 1;
        } else {
            while self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
                self.i += 1;
            }
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            if !self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
                return Err("Invalid digits after decimal point".into());
            }
            while self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
                self.i += 1;
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
                return Err("Exponent symbols should be followed by an optional '+' or '-' and then by at least one number".into());
            }
            while self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
                self.i += 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::message;

    #[test]
    fn matches_bun() {
        for (text, want) in [
            ("{", "Expected '}'"),
            ("[", "Unexpected EOF"),
            ("{\"a\":", "Unexpected EOF"),
            ("{\"a\"", "Expected ':' before value in object property definition"),
            ("nope", "Unexpected identifier \"nope\""),
            ("{not json", "Expected '}'"),
            ("{\"a\":1,}", "Property name must be a string literal"),
            ("\"abc", "Unterminated string"),
            ("{'a':1}", "Single quotes (') are not allowed in JSON"),
            ("1 2", "Unable to parse JSON string"),
            ("}", "Unexpected token '}'"),
            ("-", "Invalid number"),
            ("01", "Unable to parse JSON string"),
            ("1.", "Invalid digits after decimal point"),
            ("é", "Unrecognized token 'é'"),
            ("{\"a\":1", "Expected '}'"),
            ("[1 2]", "Expected ']'"),
            ("{,}", "Expected '}'"),
            ("[,]", "Unexpected token ','"),
            (" ", "Unexpected EOF"),
            ("/*x*/1", "Unrecognized token '/'"),
            ("\"\\x\"", "Invalid escape character x"),
        ] {
            assert_eq!(message(text), format!("JSON Parse error: {want}"), "{text:?}");
        }
    }
}
