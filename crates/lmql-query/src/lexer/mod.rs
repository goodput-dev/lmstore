//! LMQL Lexer
//!
//! Tokenizes LMQL query strings into a sequence of tokens.

pub mod token;

pub use token::{keyword_or_ident, DurationUnit, Span, Token, TokenKind};

use std::iter::Peekable;
use std::str::Chars;

/// LMQL Lexer
pub struct Lexer<'a> {
    /// Input source
    input: &'a str,
    /// Character iterator
    chars: Peekable<Chars<'a>>,
    /// Current byte position
    pos: usize,
    /// Current line number (1-indexed)
    line: usize,
    /// Current column number (1-indexed)
    column: usize,
    /// Start position of current token
    token_start: usize,
    /// Start line of current token
    token_line: usize,
    /// Start column of current token
    token_column: usize,
}

impl<'a> Lexer<'a> {
    /// Create a new lexer for the given input
    pub fn new(input: &'a str) -> Self {
        Self {
            input,
            chars: input.chars().peekable(),
            pos: 0,
            line: 1,
            column: 1,
            token_start: 0,
            token_line: 1,
            token_column: 1,
        }
    }

    /// Tokenize the entire input into a vector of tokens
    pub fn tokenize(input: &str) -> Vec<Token> {
        let mut lexer = Lexer::new(input);
        let mut tokens = Vec::new();

        loop {
            let token = lexer.next_token();
            let is_eof = token.kind == TokenKind::Eof;
            tokens.push(token);
            if is_eof {
                break;
            }
        }

        tokens
    }

    /// Get the next token
    pub fn next_token(&mut self) -> Token {
        self.skip_whitespace_and_comments();
        self.mark_token_start();

        match self.peek() {
            None => self.make_token(TokenKind::Eof),
            Some(c) => match c {
                // Single-character tokens
                '(' => self.single_char_token(TokenKind::LParen),
                ')' => self.single_char_token(TokenKind::RParen),
                '[' => self.single_char_token(TokenKind::LBracket),
                ']' => self.single_char_token(TokenKind::RBracket),
                '{' => self.single_char_token(TokenKind::LBrace),
                '}' => self.single_char_token(TokenKind::RBrace),
                ';' => self.single_char_token(TokenKind::Semicolon),
                ',' => self.single_char_token(TokenKind::Comma),
                '.' => self.single_char_token(TokenKind::Dot),
                ':' => self.single_char_token(TokenKind::Colon),
                '|' => self.single_char_token(TokenKind::Pipe),
                '+' => self.single_char_token(TokenKind::Plus),
                '-' => self.minus_or_number(),
                '*' => self.single_char_token(TokenKind::Star),
                '/' => self.single_char_token(TokenKind::Slash),
                '%' => self.single_char_token(TokenKind::Percent),

                // Multi-character operators
                '=' => self.single_char_token(TokenKind::Eq),
                '!' => self.bang_or_neq(),
                '<' => self.lt_or_lte_or_neq(),
                '>' => self.gt_or_gte(),

                // String literals
                '"' => self.string_literal(),
                '\'' => self.string_literal_single(),

                // Numbers
                '0'..='9' => self.number(),

                // Identifiers and keywords
                c if is_ident_start(c) => self.identifier(),

                // Unknown character
                _ => {
                    self.advance();
                    self.make_error(format!("unexpected character '{}'", c))
                }
            },
        }
    }

    /// Peek at the next character without consuming it
    fn peek(&mut self) -> Option<char> {
        self.chars.peek().copied()
    }

    /// Advance to the next character
    fn advance(&mut self) -> Option<char> {
        let c = self.chars.next()?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    /// Mark the start of a new token
    fn mark_token_start(&mut self) {
        self.token_start = self.pos;
        self.token_line = self.line;
        self.token_column = self.column;
    }

    /// Get the text of the current token
    fn token_text(&self) -> &str {
        &self.input[self.token_start..self.pos]
    }

    /// Create a span for the current token
    fn token_span(&self) -> Span {
        Span::new(
            self.token_start,
            self.pos,
            self.token_line,
            self.token_column,
        )
    }

    /// Create a token with the given kind
    fn make_token(&self, kind: TokenKind) -> Token {
        Token::new(kind, self.token_span(), self.token_text())
    }

    /// Create an error token
    fn make_error(&self, message: String) -> Token {
        Token::error(message, self.token_span(), self.token_text())
    }

    /// Skip whitespace and comments
    fn skip_whitespace_and_comments(&mut self) {
        loop {
            match self.peek() {
                Some(' ') | Some('\t') | Some('\n') | Some('\r') => {
                    self.advance();
                }
                Some('#') => {
                    // Line comment
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.advance();
                    }
                }
                Some('/') => {
                    // Check for // comment
                    let saved_pos = self.pos;
                    let saved_line = self.line;
                    let saved_column = self.column;
                    self.advance();
                    if self.peek() == Some('/') {
                        // Line comment
                        while let Some(c) = self.peek() {
                            if c == '\n' {
                                break;
                            }
                            self.advance();
                        }
                    } else {
                        // Not a comment, restore position
                        self.pos = saved_pos;
                        self.line = saved_line;
                        self.column = saved_column;
                        self.chars = self.input[self.pos..].chars().peekable();
                        break;
                    }
                }
                _ => break,
            }
        }
    }

    /// Consume a single character and make a token
    fn single_char_token(&mut self, kind: TokenKind) -> Token {
        self.advance();
        self.make_token(kind)
    }

    /// Handle '-' (could be minus, arrow, or negative number)
    fn minus_or_number(&mut self) -> Token {
        self.advance(); // consume '-'

        // Check for arrow '->'
        if self.peek() == Some('>') {
            self.advance();
            return self.make_token(TokenKind::Arrow);
        }

        // Check if followed by digit
        if let Some('0'..='9') = self.peek() {
            self.number_after_sign()
        } else {
            self.make_token(TokenKind::Minus)
        }
    }

    /// Handle '!' or '!='
    fn bang_or_neq(&mut self) -> Token {
        self.advance(); // consume '!'
        if self.peek() == Some('=') {
            self.advance();
            self.make_token(TokenKind::Neq)
        } else {
            self.make_error("expected '=' after '!'".to_string())
        }
    }

    /// Handle '<', '<=', or '<>'
    fn lt_or_lte_or_neq(&mut self) -> Token {
        self.advance(); // consume '<'
        match self.peek() {
            Some('=') => {
                self.advance();
                self.make_token(TokenKind::Lte)
            }
            Some('>') => {
                self.advance();
                self.make_token(TokenKind::Neq)
            }
            _ => self.make_token(TokenKind::Lt),
        }
    }

    /// Handle '>' or '>='
    fn gt_or_gte(&mut self) -> Token {
        self.advance(); // consume '>'
        if self.peek() == Some('=') {
            self.advance();
            self.make_token(TokenKind::Gte)
        } else {
            self.make_token(TokenKind::Gt)
        }
    }

    /// Parse a double-quoted string literal
    fn string_literal(&mut self) -> Token {
        self.advance(); // consume opening '"'

        let mut value = String::new();

        loop {
            match self.peek() {
                None => {
                    return self.make_error("unterminated string literal".to_string());
                }
                Some('"') => {
                    self.advance(); // consume closing '"'
                    break;
                }
                Some('\\') => {
                    self.advance(); // consume '\'
                    match self.peek() {
                        Some('n') => {
                            self.advance();
                            value.push('\n');
                        }
                        Some('r') => {
                            self.advance();
                            value.push('\r');
                        }
                        Some('t') => {
                            self.advance();
                            value.push('\t');
                        }
                        Some('\\') => {
                            self.advance();
                            value.push('\\');
                        }
                        Some('"') => {
                            self.advance();
                            value.push('"');
                        }
                        Some(c) => {
                            self.advance();
                            return self.make_error(format!("invalid escape sequence '\\{}'", c));
                        }
                        None => {
                            return self.make_error("unterminated string literal".to_string());
                        }
                    }
                }
                Some(c) => {
                    self.advance();
                    value.push(c);
                }
            }
        }

        self.make_token(TokenKind::String(value))
    }

    /// Parse a single-quoted string literal
    fn string_literal_single(&mut self) -> Token {
        self.advance(); // consume opening '\''

        let mut value = String::new();

        loop {
            match self.peek() {
                None => {
                    return self.make_error("unterminated string literal".to_string());
                }
                Some('\'') => {
                    self.advance(); // consume closing '\''
                    break;
                }
                Some('\\') => {
                    self.advance(); // consume '\'
                    match self.peek() {
                        Some('n') => {
                            self.advance();
                            value.push('\n');
                        }
                        Some('r') => {
                            self.advance();
                            value.push('\r');
                        }
                        Some('t') => {
                            self.advance();
                            value.push('\t');
                        }
                        Some('\\') => {
                            self.advance();
                            value.push('\\');
                        }
                        Some('\'') => {
                            self.advance();
                            value.push('\'');
                        }
                        Some(c) => {
                            self.advance();
                            return self.make_error(format!("invalid escape sequence '\\{}'", c));
                        }
                        None => {
                            return self.make_error("unterminated string literal".to_string());
                        }
                    }
                }
                Some(c) => {
                    self.advance();
                    value.push(c);
                }
            }
        }

        self.make_token(TokenKind::String(value))
    }

    /// Parse a number (integer, float, or duration)
    fn number(&mut self) -> Token {
        self.consume_digits();

        // Check for decimal point
        if self.peek() == Some('.') {
            // Look ahead to see if it's actually a decimal
            let text = self.token_text().to_string();
            let pos = self.pos;
            self.advance(); // consume '.'

            if let Some('0'..='9') = self.peek() {
                self.consume_digits();
                return self.finish_float_or_duration();
            } else {
                // Not a decimal, restore and return integer
                self.pos = pos;
                self.chars = self.input[self.pos..].chars().peekable();
                return self.finish_int_or_duration_from_text(&text);
            }
        }

        self.finish_int_or_duration()
    }

    /// Parse number after a leading negative sign
    fn number_after_sign(&mut self) -> Token {
        self.consume_digits();

        // Check for decimal point
        if self.peek() == Some('.') {
            let pos = self.pos;
            self.advance(); // consume '.'

            if let Some('0'..='9') = self.peek() {
                self.consume_digits();
                return self.finish_float_or_duration();
            } else {
                // Not a decimal, restore
                self.pos = pos;
                self.chars = self.input[self.pos..].chars().peekable();
            }
        }

        self.finish_int_or_duration()
    }

    /// Consume consecutive digits
    fn consume_digits(&mut self) {
        while let Some('0'..='9') = self.peek() {
            self.advance();
        }
    }

    /// Finish parsing an integer or duration
    fn finish_int_or_duration(&mut self) -> Token {
        let text = self.token_text().to_string();
        self.finish_int_or_duration_from_text(&text)
    }

    /// Finish parsing from already captured text
    fn finish_int_or_duration_from_text(&mut self, numeric_text: &str) -> Token {
        // Check for duration suffix
        if let Some(c) = self.peek() {
            if is_ident_start(c) {
                let suffix_start = self.pos;
                while let Some(c) = self.peek() {
                    if is_ident_continue(c) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                let suffix = &self.input[suffix_start..self.pos];

                if let Some(unit) = DurationUnit::from_suffix(suffix) {
                    let value: i64 = numeric_text.parse().unwrap_or(0);
                    return self.make_token(TokenKind::Duration(value, unit));
                } else {
                    return self.make_error(format!("invalid duration suffix '{}'", suffix));
                }
            }
        }

        // Plain integer
        let value: i64 = numeric_text.parse().unwrap_or(0);
        self.make_token(TokenKind::Int(value))
    }

    /// Finish parsing a float or duration with decimal
    fn finish_float_or_duration(&mut self) -> Token {
        let text = self.token_text().to_string();

        // Check for duration suffix
        if let Some(c) = self.peek() {
            if is_ident_start(c) {
                let suffix_start = self.pos;
                while let Some(c) = self.peek() {
                    if is_ident_continue(c) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                let suffix = &self.input[suffix_start..self.pos];

                if let Some(unit) = DurationUnit::from_suffix(suffix) {
                    // For duration with decimal, convert to nanos
                    let value: f64 = text.parse().unwrap_or(0.0);
                    let nanos = (value * unit.to_nanos(1) as f64) as i64;
                    return self.make_token(TokenKind::Duration(nanos, DurationUnit::Nanoseconds));
                } else {
                    return self.make_error(format!("invalid duration suffix '{}'", suffix));
                }
            }
        }

        // Plain float
        let value: f64 = text.parse().unwrap_or(0.0);
        self.make_token(TokenKind::Float(value))
    }

    /// Parse an identifier or keyword
    fn identifier(&mut self) -> Token {
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                self.advance();
            } else {
                break;
            }
        }

        let text = self.token_text();
        let kind = keyword_or_ident(text);
        self.make_token(kind)
    }
}

/// Check if a character can start an identifier
fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// Check if a character can continue an identifier
fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokenize(input: &str) -> Vec<TokenKind> {
        Lexer::tokenize(input)
            .into_iter()
            .map(|t| t.kind)
            .collect()
    }

    #[test]
    fn test_empty_input() {
        assert_eq!(tokenize(""), vec![TokenKind::Eof]);
    }

    #[test]
    fn test_whitespace() {
        assert_eq!(tokenize("   \t\n  "), vec![TokenKind::Eof]);
    }

    #[test]
    fn test_keywords() {
        assert_eq!(
            tokenize("from spans where select limit"),
            vec![
                TokenKind::From,
                TokenKind::Spans,
                TokenKind::Where,
                TokenKind::Select,
                TokenKind::Limit,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_case_insensitive_keywords() {
        assert_eq!(
            tokenize("FROM SPANS Where SELECT"),
            vec![
                TokenKind::From,
                TokenKind::Spans,
                TokenKind::Where,
                TokenKind::Select,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_identifiers() {
        assert_eq!(
            tokenize("span foo _bar baz123"),
            vec![
                TokenKind::Ident("span".to_string()),
                TokenKind::Ident("foo".to_string()),
                TokenKind::Ident("_bar".to_string()),
                TokenKind::Ident("baz123".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_operators() {
        assert_eq!(
            tokenize("= != < <= > >= <>"),
            vec![
                TokenKind::Eq,
                TokenKind::Neq,
                TokenKind::Lt,
                TokenKind::Lte,
                TokenKind::Gt,
                TokenKind::Gte,
                TokenKind::Neq,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_punctuation() {
        assert_eq!(
            tokenize("( ) [ ] , . : |"),
            vec![
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::LBracket,
                TokenKind::RBracket,
                TokenKind::Comma,
                TokenKind::Dot,
                TokenKind::Colon,
                TokenKind::Pipe,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_arithmetic() {
        assert_eq!(
            tokenize("+ - * / %"),
            vec![
                TokenKind::Plus,
                TokenKind::Minus,
                TokenKind::Star,
                TokenKind::Slash,
                TokenKind::Percent,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_integers() {
        assert_eq!(
            tokenize("0 123 456789"),
            vec![
                TokenKind::Int(0),
                TokenKind::Int(123),
                TokenKind::Int(456789),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_negative_integers() {
        assert_eq!(
            tokenize("-1 -100"),
            vec![TokenKind::Int(-1), TokenKind::Int(-100), TokenKind::Eof,]
        );
    }

    #[test]
    fn test_floats() {
        assert_eq!(
            tokenize("0.0 1.5 123.456"),
            vec![
                TokenKind::Float(0.0),
                TokenKind::Float(1.5),
                TokenKind::Float(123.456),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_durations() {
        assert_eq!(
            tokenize("1ns 100us 50ms 10s 5m 2h 1d"),
            vec![
                TokenKind::Duration(1, DurationUnit::Nanoseconds),
                TokenKind::Duration(100, DurationUnit::Microseconds),
                TokenKind::Duration(50, DurationUnit::Milliseconds),
                TokenKind::Duration(10, DurationUnit::Seconds),
                TokenKind::Duration(5, DurationUnit::Minutes),
                TokenKind::Duration(2, DurationUnit::Hours),
                TokenKind::Duration(1, DurationUnit::Days),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_double_quoted_strings() {
        let tokens = tokenize(r#""hello" "world" "with spaces""#);
        assert_eq!(
            tokens,
            vec![
                TokenKind::String("hello".to_string()),
                TokenKind::String("world".to_string()),
                TokenKind::String("with spaces".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_single_quoted_strings() {
        let tokens = tokenize(r#"'hello' 'world'"#);
        assert_eq!(
            tokens,
            vec![
                TokenKind::String("hello".to_string()),
                TokenKind::String("world".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_string_escapes() {
        let tokens = tokenize(r#""hello\nworld" "tab\there" "quote\"here""#);
        assert_eq!(
            tokens,
            vec![
                TokenKind::String("hello\nworld".to_string()),
                TokenKind::String("tab\there".to_string()),
                TokenKind::String("quote\"here".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_line_comments() {
        assert_eq!(
            tokenize("from # comment\nspans"),
            vec![TokenKind::From, TokenKind::Spans, TokenKind::Eof,]
        );

        assert_eq!(
            tokenize("from // comment\nspans"),
            vec![TokenKind::From, TokenKind::Spans, TokenKind::Eof,]
        );
    }

    #[test]
    fn test_simple_query() {
        assert_eq!(
            tokenize("from spans() | where span.name = \"test\" | limit 10"),
            vec![
                TokenKind::From,
                TokenKind::Spans,
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::Pipe,
                TokenKind::Where,
                TokenKind::Ident("span".to_string()),
                TokenKind::Dot,
                TokenKind::Ident("name".to_string()),
                TokenKind::Eq,
                TokenKind::String("test".to_string()),
                TokenKind::Pipe,
                TokenKind::Limit,
                TokenKind::Int(10),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_field_reference() {
        assert_eq!(
            tokenize("span.attributes.http.method"),
            vec![
                TokenKind::Ident("span".to_string()),
                TokenKind::Dot,
                TokenKind::Ident("attributes".to_string()),
                TokenKind::Dot,
                TokenKind::Ident("http".to_string()),
                TokenKind::Dot,
                TokenKind::Ident("method".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_trace_intrinsic() {
        assert_eq!(
            tokenize("trace:duration"),
            vec![
                TokenKind::Ident("trace".to_string()),
                TokenKind::Colon,
                TokenKind::Ident("duration".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_span_locations() {
        let tokens = Lexer::tokenize("from spans");
        assert_eq!(tokens.len(), 3);

        assert_eq!(tokens[0].span.line, 1);
        assert_eq!(tokens[0].span.column, 1);
        assert_eq!(tokens[0].text, "from");

        assert_eq!(tokens[1].span.line, 1);
        assert_eq!(tokens[1].span.column, 6);
        assert_eq!(tokens[1].text, "spans");
    }

    #[test]
    fn test_multiline_locations() {
        let tokens = Lexer::tokenize("from\nspans");
        assert_eq!(tokens.len(), 3);

        assert_eq!(tokens[0].span.line, 1);
        assert_eq!(tokens[0].span.column, 1);

        assert_eq!(tokens[1].span.line, 2);
        assert_eq!(tokens[1].span.column, 1);
    }

    #[test]
    fn test_boolean_literals() {
        assert_eq!(
            tokenize("true false TRUE FALSE"),
            vec![
                TokenKind::True,
                TokenKind::False,
                TokenKind::True,
                TokenKind::False,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_logical_operators() {
        assert_eq!(
            tokenize("and or not"),
            vec![
                TokenKind::And,
                TokenKind::Or,
                TokenKind::Not,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_matches_keyword() {
        assert_eq!(
            tokenize("matches MATCHES"),
            vec![TokenKind::Matches, TokenKind::Matches, TokenKind::Eof]
        );
    }

    #[test]
    fn test_matches_in_expression() {
        assert_eq!(
            tokenize("span.name matches \"test\""),
            vec![
                TokenKind::Ident("span".to_string()),
                TokenKind::Dot,
                TokenKind::Ident("name".to_string()),
                TokenKind::Matches,
                TokenKind::String("test".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_braces() {
        assert_eq!(
            tokenize("{ }"),
            vec![
                TokenKind::LBrace,
                TokenKind::RBrace,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_arrow() {
        assert_eq!(
            tokenize("->"),
            vec![TokenKind::Arrow, TokenKind::Eof]
        );
    }

    #[test]
    fn test_arrow_with_spans() {
        assert_eq!(
            tokenize("span() -> span()"),
            vec![
                TokenKind::Ident("span".to_string()),
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::Arrow,
                TokenKind::Ident("span".to_string()),
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_within_keyword() {
        assert_eq!(
            tokenize("within 5s"),
            vec![
                TokenKind::Within,
                TokenKind::Duration(5, DurationUnit::Seconds),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_match_pattern_tokens() {
        assert_eq!(
            tokenize("match { span() -> span() within 1s }"),
            vec![
                TokenKind::Match,
                TokenKind::LBrace,
                TokenKind::Ident("span".to_string()),
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::Arrow,
                TokenKind::Ident("span".to_string()),
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::Within,
                TokenKind::Duration(1, DurationUnit::Seconds),
                TokenKind::RBrace,
                TokenKind::Eof,
            ]
        );
    }
}
