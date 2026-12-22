//! Where and why CPython 3.12's `json` module gives up on a document. FastAPI puts both into
//! the `422` body.

/// Deeper documents are not analysed.
const MAX_DEPTH: usize = 128;

type Failure = (usize, &'static str);

/// The character position and message, or `None` when CPython would accept the text or it is
/// nested too deeply.
pub(super) fn locate(text: &str) -> Option<Failure> {
    let mut scanner = Scanner {
        text: text.chars().collect(),
        at: 0,
        depth: 0,
    };
    scanner.document().err().flatten()
}

struct Scanner {
    text: Vec<char>,
    at: usize,
    depth: usize,
}

type Scan = Result<(), Option<Failure>>;

impl Scanner {
    fn document(&mut self) -> Scan {
        self.space();
        self.value()?;
        self.space();
        if self.at < self.text.len() {
            return self.fail("Extra data");
        }
        Ok(())
    }

    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.at += 1;
        }
    }

    fn fail(&self, message: &'static str) -> Scan {
        Err(Some((self.at, message)))
    }

    fn value(&mut self) -> Scan {
        match self.peek() {
            Some('"') => self.string(),
            Some(open @ ('{' | '[')) => {
                if self.depth == MAX_DEPTH {
                    return Err(None);
                }
                self.depth += 1;
                self.at += 1;
                self.space();
                self.members(open == '{')?;
                self.depth -= 1;
                Ok(())
            }
            _ => self.literal(),
        }
    }

    fn members(&mut self, object: bool) -> Scan {
        let close = if object { '}' } else { ']' };
        if self.peek() == Some(close) {
            self.at += 1;
            return Ok(());
        }
        loop {
            if object {
                if self.peek() != Some('"') {
                    return self.fail("Expecting property name enclosed in double quotes");
                }
                self.string()?;
                self.space();
                if self.peek() != Some(':') {
                    return self.fail("Expecting ':' delimiter");
                }
                self.at += 1;
                self.space();
            }
            self.value()?;
            self.space();
            match self.peek() {
                Some(end) if end == close => {
                    self.at += 1;
                    return Ok(());
                }
                Some(',') => self.at += 1,
                _ => return self.fail("Expecting ',' delimiter"),
            }
            self.space();
        }
    }

    fn string(&mut self) -> Scan {
        let unterminated = Err(Some((self.at, "Unterminated string starting at")));
        self.at += 1;
        while let Some(character) = self.peek() {
            match character {
                '"' => {
                    self.at += 1;
                    return Ok(());
                }
                '\0'..='\u{1f}' => return self.fail("Invalid control character at"),
                '\\' => match self.text.get(self.at + 1) {
                    None => return unterminated,
                    Some('u') => {
                        let digits = self.text.get(self.at + 2..self.at + 6);
                        // CPython wants one more character after the four digits.
                        let complete = self.at + 6 < self.text.len()
                            && digits.is_some_and(|d| d.iter().all(char::is_ascii_hexdigit));
                        if !complete {
                            self.at += 1;
                            return self.fail("Invalid \\uXXXX escape");
                        }
                        self.at += 6;
                    }
                    Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => self.at += 2,
                    Some(_) => return self.fail("Invalid \\escape"),
                },
                _ => self.at += 1,
            }
        }
        unterminated
    }

    fn literal(&mut self) -> Scan {
        let rest = &self.text[self.at..];
        for word in ["null", "true", "false", "NaN", "Infinity", "-Infinity"] {
            if rest.iter().copied().take(word.len()).eq(word.chars()) {
                self.at += word.len();
                return Ok(());
            }
        }
        let digits = |from: usize| {
            let tail = rest.get(from..).unwrap_or_default();
            tail.iter().take_while(|c| c.is_ascii_digit()).count()
        };
        let sign = usize::from(rest.first() == Some(&'-'));
        let mut end = match rest.get(sign) {
            Some('0') => sign + 1,
            Some('1'..='9') => sign + digits(sign),
            _ => return self.fail("Expecting value"),
        };
        if rest.get(end) == Some(&'.') && digits(end + 1) > 0 {
            end += 1 + digits(end + 1);
        }
        if matches!(rest.get(end), Some('e' | 'E')) {
            let sign = usize::from(matches!(rest.get(end + 1), Some('+' | '-')));
            let count = digits(end + 1 + sign);
            if count > 0 {
                end += 1 + sign + count;
            }
        }
        self.at += end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::locate;

    /// Measured with CPython; the two trailing commas as 3.12 reports them.
    #[test]
    fn positions_and_messages_match_cpython() {
        for (text, position, message) in CASES {
            assert_eq!(locate(text), Some((*position, *message)), "{text:?}");
        }
    }

    #[test]
    fn valid_and_very_deep_documents_have_no_position() {
        assert_eq!(locate(" {\"a\": [1, -0.5e+3, null, \"\\u00e9\"]} "), None);
        assert_eq!(locate("NaN"), None);
        assert_eq!(locate(&"[".repeat(100_000)), None);
    }

    #[rustfmt::skip]
    const CASES: &[(&str, usize, &str)] = &[
        ("", 0, "Expecting value"),
        ("   ", 3, "Expecting value"),
        ("{", 1, "Expecting property name enclosed in double quotes"),
        ("{\"a\"", 4, "Expecting ':' delimiter"),
        ("{\"a\":", 5, "Expecting value"),
        ("{\"a\":1", 6, "Expecting ',' delimiter"),
        ("{\"a\":1,", 7, "Expecting property name enclosed in double quotes"),
        ("{\"a\" 1}", 5, "Expecting ':' delimiter"),
        ("{a:1}", 1, "Expecting property name enclosed in double quotes"),
        ("{\"a\":1 \"b\":2}", 7, "Expecting ',' delimiter"),
        ("[", 1, "Expecting value"),
        ("[1", 2, "Expecting ',' delimiter"),
        ("[1 2]", 3, "Expecting ',' delimiter"),
        ("nul", 0, "Expecting value"),
        ("tru", 0, "Expecting value"),
        ("{\"密码\":x}", 6, "Expecting value"),
        ("\"abc", 0, "Unterminated string starting at"),
        ("\"a\\", 0, "Unterminated string starting at"),
        ("\"a\\x\"", 2, "Invalid \\escape"),
        ("\"a\\u12\"", 3, "Invalid \\uXXXX escape"),
        ("\"a\\u12g4\"", 3, "Invalid \\uXXXX escape"),
        ("\"a\\u1234", 3, "Invalid \\uXXXX escape"),
        ("\"a\nb\"", 2, "Invalid control character at"),
        ("{\"a\":1}x", 7, "Extra data"),
        ("01", 1, "Extra data"),
        ("-", 0, "Expecting value"),
        ("1.", 1, "Extra data"),
        ("1e", 1, "Extra data"),
        (".5", 0, "Expecting value"),
        ("{\"username\":\"admin\",\"password\":}", 31, "Expecting value"),
        ("username=admin", 0, "Expecting value"),
        ("\0", 0, "Expecting value"),
        ("[1]]", 3, "Extra data"),
        ("{'a':1}", 1, "Expecting property name enclosed in double quotes"),
        ("{\"a\":tru}", 5, "Expecting value"),
        ("{\"a\":-x}", 5, "Expecting value"),
        ("[1,]", 3, "Expecting value"),
        ("{\"a\":1,}", 7, "Expecting property name enclosed in double quotes"),
    ];
}
