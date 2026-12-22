//! Encodes and decodes Cursor JSON streaming payloads.
use crate::{Error, Result};

#[derive(Debug, PartialEq)]
pub(crate) enum StringFieldEvent {
    Delta { name: String, text: String },
    End { name: String },
}

#[derive(Default)]
pub(crate) struct JsonStringFields {
    state: State,
    key: String,
    string: JsonString,
    skipped: SkippedValue,
}

#[derive(Default)]
enum State {
    #[default]
    Object,
    Key,
    KeyString,
    Colon,
    Value,
    ValueString,
    SkipValue,
    AfterValue,
    Done,
}

impl JsonStringFields {
    pub fn push(&mut self, input: &str) -> Result<Vec<StringFieldEvent>> {
        let mut events = Vec::new();
        let mut rest = input;
        while !rest.is_empty() {
            if matches!(self.state, State::KeyString | State::ValueString)
                && matches!(self.string, JsonString::Plain)
            {
                let len = rest
                    .as_bytes()
                    .iter()
                    .position(|&b| b == b'"' || b == b'\\' || b < 32)
                    .unwrap_or(rest.len());
                if len > 0 {
                    let (text, tail) = rest.split_at(len);
                    if matches!(self.state, State::KeyString) {
                        self.key.push_str(text)
                    } else {
                        push_delta(&mut events, &self.key, text)
                    }
                    rest = tail;
                    continue;
                }
            }
            let ch = rest.chars().next().unwrap();
            self.consume(ch, &mut events)?;
            rest = &rest[ch.len_utf8()..];
        }
        Ok(events)
    }

    fn consume(&mut self, character: char, events: &mut Vec<StringFieldEvent>) -> Result<()> {
        match self.state {
            State::Object => match character {
                '{' => self.state = State::Key,
                value if value.is_whitespace() => {}
                _ => return Err(protocol("tool arguments must start with an object")),
            },
            State::Key => match character {
                '"' => {
                    self.key.clear();
                    self.string = JsonString::Plain;
                    self.state = State::KeyString;
                }
                '}' => self.state = State::Done,
                value if value.is_whitespace() => {}
                _ => return Err(protocol("expected a tool argument name")),
            },
            State::KeyString => match self.string.push(character)? {
                StringStep::Text(text) => self.key.push(text),
                StringStep::End => self.state = State::Colon,
                StringStep::Pending => {}
            },
            State::Colon => match character {
                ':' => self.state = State::Value,
                value if value.is_whitespace() => {}
                _ => return Err(protocol("expected ':' after tool argument name")),
            },
            State::Value => match character {
                '"' => {
                    self.string = JsonString::Plain;
                    self.state = State::ValueString;
                }
                value if value.is_whitespace() => {}
                value => {
                    self.skipped.start(value);
                    self.state = State::SkipValue;
                }
            },
            State::ValueString => match self.string.push(character)? {
                StringStep::Text(text) => {
                    push_delta(events, &self.key, text.encode_utf8(&mut [0; 4]))
                }
                StringStep::End => {
                    events.push(StringFieldEvent::End {
                        name: self.key.clone(),
                    });
                    self.state = State::AfterValue;
                }
                StringStep::Pending => {}
            },
            State::SkipValue => {
                if let Some(terminal) = self.skipped.push(character) {
                    self.state = match terminal {
                        ',' => State::Key,
                        '}' => State::Done,
                        _ => return Err(protocol("invalid skipped JSON value terminator")),
                    };
                }
            }
            State::AfterValue => match character {
                ',' => self.state = State::Key,
                '}' => self.state = State::Done,
                value if value.is_whitespace() => {}
                _ => return Err(protocol("expected ',' after tool argument value")),
            },
            State::Done if character.is_whitespace() => {}
            State::Done => return Err(protocol("data after tool arguments object")),
        }
        Ok(())
    }
}

fn push_delta(events: &mut Vec<StringFieldEvent>, name: &str, text: &str) {
    if let Some(StringFieldEvent::Delta {
        name: previous_name,
        text: previous_text,
    }) = events.last_mut()
    {
        if previous_name == name {
            previous_text.push_str(text);
            return;
        }
    }
    events.push(StringFieldEvent::Delta {
        name: name.into(),
        text: text.into(),
    });
}

#[derive(Default)]
enum JsonString {
    #[default]
    Plain,
    Escape,
    LowSlash(u32),
    LowU(u32),
    Hex {
        value: u32,
        left: u8,
    },
}
enum StringStep {
    Text(char),
    End,
    Pending,
}

impl JsonString {
    fn push(&mut self, ch: char) -> Result<StringStep> {
        use JsonString::*;
        use StringStep::*;
        *self = match *self {
            Plain => match ch {
                '"' => return Ok(End),
                '\\' => Escape,
                _ => return Err(protocol("control character in JSON string")),
            },
            Escape if ch == 'u' => Hex { value: 0, left: 4 },
            Escape => {
                *self = Plain;
                return Ok(Text(match ch {
                    '"' | '\\' | '/' => ch,
                    'b' => '\x08',
                    'f' => '\x0c',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return Err(protocol("invalid JSON string escape")),
                }));
            }
            Hex { value, left } => {
                let digit = ch
                    .to_digit(16)
                    .ok_or_else(|| protocol("invalid JSON unicode escape"))?;
                let value = value * 16 + digit;
                if left > 1 {
                    Hex {
                        value,
                        left: left - 1,
                    }
                } else if (0xd800..=0xdbff).contains(&value) {
                    LowSlash(value)
                } else {
                    let scalar = if value > 0xffff {
                        let low = value & 0xffff;
                        if !(0xdc00..=0xdfff).contains(&low) {
                            return Err(protocol("invalid JSON low surrogate"));
                        }
                        0x10000 + (((value >> 16) - 0xd800) << 10) + (low - 0xdc00)
                    } else {
                        value
                    };
                    *self = Plain;
                    return char::from_u32(scalar)
                        .map(Text)
                        .ok_or_else(|| protocol("invalid JSON unicode escape"));
                }
            }
            LowSlash(high) if ch == '\\' => LowU(high),
            LowU(high) if ch == 'u' => Hex {
                value: high,
                left: 4,
            },
            _ => return Err(protocol("expected JSON low surrogate")),
        };
        Ok(Pending)
    }
}

#[derive(Default)]
struct SkippedValue {
    depth: usize,
    string: bool,
    escaped: bool,
}

impl SkippedValue {
    fn start(&mut self, first: char) {
        *self = Self::default();
        self.observe(first);
    }

    fn push(&mut self, character: char) -> Option<char> {
        if !self.string && self.depth == 0 && matches!(character, ',' | '}') {
            return Some(character);
        }
        self.observe(character);
        None
    }

    fn observe(&mut self, character: char) {
        if self.string {
            if self.escaped {
                self.escaped = false;
            } else if character == '\\' {
                self.escaped = true;
            } else if character == '"' {
                self.string = false;
            }
            return;
        }
        match character {
            '"' => self.string = true,
            '{' | '[' => self.depth += 1,
            '}' | ']' => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
    }
}

fn protocol(message: &str) -> Error {
    Error::Protocol(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_strings_and_surrogates() {
        let mut parser = JsonStringFields::default();
        let mut text = String::new();
        for part in [
            r#"{"na\u00"#,
            r#"6de":"中文abc\n\ud83"#,
            r#"d\"#,
            r#"ude00\t"}"#,
        ] {
            for event in parser.push(part).unwrap() {
                if let StringFieldEvent::Delta { name, text: value } = event {
                    assert_eq!(name, "name");
                    text.push_str(&value)
                }
            }
        }
        assert_eq!(text, "中文abc\n😀\t");
    }
    #[test]
    fn rejects_unpaired_surrogates() {
        for bad in [
            r#"{"k":"\udfff"}"#,
            r#"{"k":"\ud800\u0000"}"#,
            r#"{"k":"\ud800x"}"#,
        ] {
            assert!(JsonStringFields::default().push(bad).is_err());
        }
    }
}
