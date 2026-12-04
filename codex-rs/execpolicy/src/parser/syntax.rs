use crate::Error;
use crate::ErrorLocation;
use crate::Result;
use crate::TextPosition;
use crate::TextRange;
use std::collections::BTreeMap;

pub(super) enum Literal {
    String(String),
    List(Vec<Literal>),
    Bool(bool),
}

pub(super) type Arguments = BTreeMap<&'static str, Literal>;

#[derive(Clone, Copy)]
pub(super) enum Function {
    PrefixRule,
    NetworkRule,
    HostExecutable,
}

pub(super) struct Call {
    pub function: Function,
    pub args: Arguments,
    pub location: ErrorLocation,
}

pub(super) struct Reader<'a> {
    path: &'a str,
    rest: &'a str,
    position: TextPosition,
}

impl<'a> Reader<'a> {
    pub(super) fn new(path: &'a str, source: &'a str) -> Self {
        Self {
            path,
            rest: source,
            position: TextPosition { line: 1, column: 1 },
        }
    }

    pub(super) fn next_call(&mut self) -> Result<Option<Call>> {
        self.whitespace();
        if self.rest.is_empty() {
            return Ok(None);
        }
        let start = self.position;
        if start.column != 1 {
            return Err(self.error("unexpected indentation"));
        }
        let name = self.ident();
        let (function, parameters): (_, &[&'static str]) = match name {
            "prefix_rule" => (
                Function::PrefixRule,
                &[
                    "pattern",
                    "decision",
                    "match",
                    "not_match",
                    "justification",
                    "canonical_matching",
                ],
            ),
            "network_rule" => (
                Function::NetworkRule,
                &["host", "protocol", "decision", "justification"],
            ),
            "host_executable" => (Function::HostExecutable, &["name", "paths"]),
            _ => return Err(self.error("expected prefix_rule, network_rule, or host_executable")),
        };
        self.horizontal();
        self.expect('(')?;
        let mut args = Arguments::new();
        let mut named = false;
        self.whitespace();
        while !self.eat(')') {
            let key = self.ident();
            let value;
            let parameter = if key.is_empty() || matches!(key, "True" | "False") {
                if named {
                    return Err(self.error("positional argument after named argument"));
                }
                value = if key.is_empty() {
                    self.literal(/*depth*/ 0)?
                } else {
                    Literal::Bool(key == "True")
                };
                parameters
                    .get(args.len())
                    .ok_or_else(|| self.error("too many arguments"))?
            } else {
                named = true;
                self.whitespace();
                self.expect('=')?;
                let parameter = parameters
                    .iter()
                    .find(|parameter| **parameter == key)
                    .ok_or_else(|| self.error(format!("unknown argument {key}")))?;
                self.whitespace();
                value = self.literal(/*depth*/ 0)?;
                parameter
            };
            if args.insert(*parameter, value).is_some() {
                return Err(self.error(format!("duplicate argument {parameter}")));
            }
            self.whitespace();
            if !self.eat(',') {
                self.expect(')')?;
                break;
            }
            self.whitespace();
        }
        let location = self.location(start);
        self.horizontal();
        self.comment();
        if !self.rest.is_empty() && !self.newline() {
            return Err(self.error("expected newline after rule"));
        }
        Ok(Some(Call {
            function,
            args,
            location,
        }))
    }

    fn literal(&mut self, depth: usize) -> Result<Literal> {
        match self.rest.chars().next() {
            Some('[') if depth < 2 => {
                self.bump();
                let mut values = Vec::new();
                self.whitespace();
                while !self.eat(']') {
                    values.push(self.literal(depth + 1)?);
                    self.whitespace();
                    if !self.eat(',') {
                        self.expect(']')?;
                        break;
                    }
                    self.whitespace();
                }
                Ok(Literal::List(values))
            }
            Some(quote @ ('"' | '\'')) => self.string(quote).map(Literal::String),
            _ => match self.ident() {
                key @ ("True" | "False") => Ok(Literal::Bool(key == "True")),
                _ => Err(self
                    .error("expected string, boolean, or list literal (at most two list levels)")),
            },
        }
    }

    fn string(&mut self, quote: char) -> Result<String> {
        self.bump();
        let mut result = String::new();
        loop {
            let ch = match self.bump() {
                Some(c) if c == quote => return Ok(result),
                None | Some('\r' | '\n') => return Err(self.error("unterminated string")),
                Some('\\') if self.newline() => continue,
                Some('\\') => match self.bump() {
                    Some(c @ ('\\' | '"' | '\'')) => c,
                    Some('a') => '\x07',
                    Some('b') => '\x08',
                    Some('f') => '\x0c',
                    Some('v') => '\x0b',
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some(c @ ('x' | 'u' | 'U')) => {
                        let digits = match c {
                            'x' => 2,
                            'u' => 4,
                            _ => 8,
                        };
                        let mut n = 0;
                        for _ in 0..digits {
                            let d = self
                                .bump()
                                .and_then(|c| c.to_digit(/*radix*/ 16))
                                .ok_or_else(|| self.error("invalid hexadecimal escape"))?;
                            n = n * 16 + d;
                        }
                        char::from_u32(n).ok_or_else(|| self.error("invalid Unicode scalar"))?
                    }
                    _ => return Err(self.error("unsupported string escape")),
                },
                Some(c) => c,
            };
            result.push(ch);
        }
    }

    fn ident(&mut self) -> &'a str {
        let start = self.rest;
        while self
            .rest
            .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        {
            self.bump();
        }
        &start[..start.len() - self.rest.len()]
    }

    fn horizontal(&mut self) {
        while self.rest.starts_with([' ', '\t']) {
            self.bump();
        }
    }

    fn comment(&mut self) {
        if self.eat('#') {
            while !self.rest.is_empty() && !self.rest.starts_with(['\n', '\r']) {
                self.bump();
            }
        }
    }

    fn newline(&mut self) -> bool {
        if self.rest.starts_with("\r\n") {
            self.bump();
        }
        self.eat('\n')
    }

    fn whitespace(&mut self) {
        loop {
            self.horizontal();
            self.comment();
            if !self.newline() {
                break;
            }
        }
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.rest.starts_with(ch) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, ch: char) -> Result<()> {
        if self.eat(ch) {
            Ok(())
        } else {
            Err(self.error(format!("expected '{ch}'")))
        }
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        self.rest = &self.rest[c.len_utf8()..];
        if c == '\n' {
            self.position.line += 1;
            self.position.column = 1;
        } else {
            self.position.column += 1;
        }
        Some(c)
    }

    fn location(&self, start: TextPosition) -> ErrorLocation {
        ErrorLocation {
            path: self.path.to_owned(),
            range: TextRange {
                start,
                end: self.position,
            },
        }
    }

    fn error(&self, message: impl Into<String>) -> Error {
        Error::Parse {
            location: self.location(self.position),
            message: message.into(),
        }
    }
}
