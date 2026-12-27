use std::collections::HashMap;
use std::num::{ParseIntError, ParseFloatError};
use std::{io, fmt};
use std::str::{from_utf8, FromStr};

use super::{
    Attribute, AttributeType, Command, Header, IdCode, InvalidAttributeType, InvalidIdCode,
    InvalidMiscAttributeSubtype, InvalidReferenceIndex, InvalidScopeType, InvalidTimescaleUnit,
    InvalidValue, InvalidVarType, MiscAttributeSubtype, ReferenceIndex, Scope, ScopeItem,
    ScopeType, SimulationCommand, Value, Var,
};

fn whitespace_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\n' | b'\r' | b'\t')
}

/// VCD parser.
///
/// Wraps [`std::io::BufRead`] and acts as an iterator of [`Command`]s.
///
/// ### Example
///
/// ```ignore
/// # use std::error::Error;
/// # fn main() -> Result<(), Box<dyn Error>> {
/// use std::{io::BufReader, fs::File};
/// use vcd::{Parser, Command};
///
/// let mut reader = Parser::new(BufReader::new(File::open("test.vcd")?));
/// let header = reader.parse_header()?;
///
/// while let Some(command) = reader.next().transpose()? {
///     match command {
///         Command::Timestamp(t) => println!("Time is {t}"),
///         Command::ChangeScalar(i, v) => println!("{i} set to {v}"),
///         Command::ChangeVector(i, v) => println!("{i} set to {v}"),
///         Command::ChangeReal(i, v) => println!("{i} set to {v}"),
///         Command::ChangeString(i, v) => println!("{i} set to {v}"),
///         command => println!("Unexpected {command:?} at line {line}", line = reader.line()),
///     }
/// }
/// # Ok(()) }
/// ```
///
/// ### Error handling
///
/// The `Parser` methods return an [`std::io::Error`]. To extract a VCD-specific
/// error type and line number for [`std::io::ErrorKind::InvalidData`], the
/// error can be downcast to [`ParseError`]:
///
/// ```ignore
/// use vcd::{Parser, ParseError, ParseErrorKind};
/// let text = "AAAAA";
/// let res = Parser::new(text.as_bytes()).parse_header();
/// let err: std::io::Error = res.unwrap_err();
/// let vcd_err: Option<&ParseError> = err.get_ref().and_then(|e| e.downcast_ref());
/// assert_eq!(vcd_err.unwrap().line(), 1);
/// assert!(matches!(vcd_err.unwrap().kind(), ParseErrorKind::UnexpectedCharacter));
/// ```
pub struct Parser<R> {
    reader: R,
    line: u64,
    end_of_line: bool,
    simulation_command: Option<SimulationCommand>,
    gtkwave_extensions: bool,
    ignore_unknown_attributes: bool,
    /// IDs too long to encode in an [`IdCode`] directly, mapped to the codes
    /// handed out for them.
    long_ids: HashMap<Box<[u8]>, IdCode>,
}

impl<R: io::BufRead> Parser<R> {
    /// Creates a parser wrapping an [`io::BufRead`].
    ///
    /// ### From a string
    /// ```ignore
    /// let s = "...";
    /// let mut vcd = vcd::Parser::new(s.as_bytes());
    /// ```
    ///
    /// ### From a file
    /// ```ignore
    /// use std::{fs::File, io::BufReader};
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let name = "foo.vcd";
    /// let mut vcd = vcd::Parser::new(BufReader::new(File::open(name)?));
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(reader: R) -> Parser<R> {
        Parser {
            reader,
            line: 1,
            end_of_line: false,
            simulation_command: None,
            gtkwave_extensions: false,
            ignore_unknown_attributes: false,
            long_ids: HashMap::new(),
        }
    }

    /// Enable parsing of GTKWave/FST extensions to VCD
    /// (attribute commands, extended scope types, extended var types).
    pub fn with_gtkwave_extensions(mut self, enable: bool) -> Self {
        self.gtkwave_extensions = enable;
        self
    }

    /// When GTKWave extensions are enabled, ignore unrecognized attribute types/subtypes
    /// instead of returning an error. Unrecognized attributes will be silently skipped.
    /// Has no effect when gtkwave_extensions is false.
    pub fn with_ignore_unknown_attributes(mut self, ignore: bool) -> Self {
        self.ignore_unknown_attributes = ignore;
        self
    }

    /// Get the wrapped [`io::BufRead`].
    ///
    /// Moving the cursor position may confuse the parser.
    pub fn reader(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Get the current line number.
    ///
    /// The line number is 1-indexed (first line is numbered 1).
    pub fn line(&self) -> u64 {
        self.line
    }

    fn error(&self, k: impl Into<ParseErrorKind>) -> ParseError {
        ParseError { line: self.line, kind: k.into() }
    }

    fn read_byte_or_eof(&mut self) -> Result<Option<u8>, io::Error> {
        let b = io::Read::bytes(&mut self.reader).next().transpose();

        // delay incrementing the line number until the first character of the next line
        // so that errors at the end of the line refer to the correct line number
        if self.end_of_line {
            self.line += 1;
        }
        self.end_of_line = matches!(b, Ok(Some(b'\n')));

        b
    }

    fn read_byte(&mut self) -> Result<u8, io::Error> {
        match self.read_byte_or_eof()? {
            None => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected end of VCD file",
            )),
            Some(v) => Ok(v),
        }
    }

    fn read_token<'a>(&mut self, buf: &'a mut [u8]) -> Result<&'a [u8], io::Error> {
        let mut len = 0;
        loop {
            let b = self.read_byte()?;
            if whitespace_byte(b) {
                if len > 0 {
                    break;
                } else {
                    continue;
                }
            }

            if let Some(p) = buf.get_mut(len) {
                *p = b;
            } else {
                return Err(self.error(ParseErrorKind::TokenTooLong).into());
            }

            len += 1;
        }
        Ok(&buf[..len])
    }

    fn read_token_str<'a>(&mut self, buf: &'a mut [u8]) -> Result<&'a str, io::Error> {
        from_utf8(self.read_token(buf)?).map_err(|_| self.error(ParseErrorKind::InvalidUtf8).into())
    }

    fn read_token_string(&mut self) -> Result<String, io::Error> {
        let mut r = Vec::new();
        loop {
            let b = self.read_byte()?;
            if whitespace_byte(b) {
                if r.is_empty() {
                    continue;
                } else {
                    break;
                }
            }
            r.push(b);
        }
        String::from_utf8(r).map_err(|_| self.error(ParseErrorKind::InvalidUtf8).into())
    }

    fn read_token_parse<T>(&mut self) -> Result<T, io::Error>
    where
        T: FromStr,
        <T as FromStr>::Err: Into<ParseErrorKind>,
    {
        let mut buf = [0; 32];
        let tok = self.read_token_str(&mut buf)?;
        tok.parse()
            .map_err(|e| self.error(e).into())
    }

    fn read_command_end(&mut self) -> Result<(), io::Error> {
        let mut buf = [0; 8];
        let tok = self.read_token(&mut buf)?;
        if tok == b"$end" {
            Ok(())
        } else {
            Err(self.error(ParseErrorKind::ExpectedEndCommand).into())
        }
    }

    fn read_string_command(&mut self) -> Result<String, io::Error> {
        let mut r = Vec::new();
        loop {
            r.push(self.read_byte()?);
            if r.ends_with(b"$end") {
                break;
            }
        }
        let len = r.len() - 4;
        r.truncate(len);

        let s = from_utf8(&r).map_err(|_| io::Error::from(self.error(ParseErrorKind::InvalidUtf8)))?;
        Ok(s.trim().to_string()) // TODO: don't reallocate
    }

    fn skip_to_end(&mut self) -> Result<(), io::Error> {
        let mut buf = [0; 64];
        loop {
            let tok = self.read_token(&mut buf)?;
            if tok == b"$end" {
                return Ok(());
            }
        }
    }

    fn parse_attribute_begin(&mut self) -> Result<Option<Command>, io::Error> {
        let mut buf = [0; 32];
        let type_str = self.read_token_str(&mut buf)?.to_owned();

        let attr_type = match type_str.parse::<AttributeType>() {
            Ok(t) => t,
            Err(e) => {
                if self.ignore_unknown_attributes {
                    self.skip_to_end()?;
                    return Ok(None);
                }
                return Err(self.error(e).into());
            }
        };

        let subtype = self.read_token_string()?;

        // For misc type, validate the hex subtype if not ignoring unknowns
        if attr_type == AttributeType::Misc && !self.ignore_unknown_attributes {
            MiscAttributeSubtype::from_hex(&subtype).map_err(|e| self.error(e))?;
        }

        // Read remaining tokens: collect name and arg
        // The format is: $attrbegin <type> <subtype> [<name>] [<arg>...] $end
        // We read all tokens until $end, treating the last numeric one as arg and
        // everything between subtype and that as the name.
        let mut tokens = Vec::new();
        let mut buf = [0; 256];
        loop {
            let tok = self.read_token_str(&mut buf)?.to_owned();
            if tok == "$end" {
                break;
            }
            tokens.push(tok);
        }

        let (name, arg) = match tokens.len() {
            0 => (String::new(), 0i64),
            1 => {
                // Could be just an arg or just a name
                match tokens[0].parse::<i64>() {
                    Ok(v) => (String::new(), v),
                    Err(_) => (tokens.into_iter().next().unwrap(), 0i64),
                }
            }
            _ => {
                // Last token is the arg, everything else is the name
                let arg = tokens.last().unwrap().parse::<i64>().unwrap_or(0);
                let name = tokens[..tokens.len()-1].join(" ");
                (name, arg)
            }
        };

        Ok(Some(Command::AttributeBegin(attr_type, subtype, name, arg)))
    }

    fn parse_command(&mut self) -> Result<Command, io::Error> {
        use Command::*;
        use SimulationCommand::*;

        let mut cmdbuf = [0; 16];
        let cmd = self.read_token(&mut cmdbuf)?;

        match cmd {
            b"comment" => Ok(Comment(self.read_string_command()?)),
            b"date" => Ok(Date(self.read_string_command()?)),
            b"version" => Ok(Version(self.read_string_command()?)),
            b"timescale" => {
                let (mut buf, mut buf2) = ([0; 8], [0; 8]);
                let tok = self.read_token_str(&mut buf)?;
                // Support both "1ps" and "1 ps"
                let (num_str, unit_str) = match tok.find(|c: char| !c.is_numeric()) {
                    Some(idx) => (&tok[0..idx], &tok[idx..]),
                    None => (tok, self.read_token_str(&mut buf2)?),
                };
                let quantity = num_str
                    .parse()
                    .map_err(|e| self.error(e))?;
                let unit = unit_str
                    .parse()
                    .map_err(|e| self.error(e))?;
                self.read_command_end()?;
                Ok(Timescale(quantity, unit))
            }
            b"scope" => {
                let mut buf = [0; 32];
                let tok = self.read_token_str(&mut buf)?;
                let scope_type = ScopeType::from_str_ext(tok, self.gtkwave_extensions)
                    .map_err(|e| self.error(e))?;
                let identifier = self.read_token_string()?;
                self.read_command_end()?;
                Ok(ScopeDef(scope_type, identifier))
            }
            b"upscope" => {
                self.read_command_end()?;
                Ok(Upscope)
            }
            b"var" => {
                let mut vt_buf = [0; 32];
                let vt_tok = self.read_token_str(&mut vt_buf)?;
                let var_type = super::VarType::from_str_ext(vt_tok, self.gtkwave_extensions)
                    .map_err(|e| self.error(e))?;
                let size = self.read_token_parse()?;
                let code = self.read_id_code()?;
                let reference = self.read_token_string()?;

                let mut buf = [0; 32];
                let mut tok = self.read_token_str(&mut buf)?;
                let index = {
                    if tok.starts_with('[') {
                        let r = Some(tok.parse::<ReferenceIndex>().map_err(|e| self.error(e))?);
                        tok = self.read_token_str(&mut buf)?;
                        r
                    } else {
                        None
                    }
                };

                if tok.as_bytes() != b"$end" {
                    return Err(self.error(ParseErrorKind::ExpectedEndCommand).into());
                }
                Ok(VarDef(var_type, size, code, reference, index))
            }
            b"enddefinitions" => {
                self.read_command_end()?;
                Ok(Enddefinitions)
            }

            // Simulation commands
            b"dumpall" => self.begin_simulation_command(Dumpall),
            b"dumpoff" => self.begin_simulation_command(Dumpoff),
            b"dumpon" => self.begin_simulation_command(Dumpon),
            b"dumpvars" => self.begin_simulation_command(Dumpvars),

            b"end" => {
                if let Some(c) = self.simulation_command.take() {
                    Ok(End(c))
                } else {
                    Err(self.error(ParseErrorKind::UnmatchedEnd).into())
                }
            }

            b"attrbegin" if self.gtkwave_extensions => {
                match self.parse_attribute_begin()? {
                    Some(cmd) => Ok(cmd),
                    // Attribute was skipped; delegate to next() which handles
                    // the leading '$' of the next command.
                    None => self.next().unwrap_or_else(|| {
                        Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "unexpected end of VCD file after skipped attribute",
                        ))
                    }),
                }
            }
            b"attrend" if self.gtkwave_extensions => {
                self.read_command_end()?;
                Ok(AttributeEnd)
            }

            _ => Err(self.error(ParseErrorKind::UnknownCommand).into()),
        }
    }

    /// Reads an ID token. IDs that fit are encoded directly; longer ones (the
    /// VCD standard puts no limit on their length) are given a code from a
    /// reserved range, the same code each time the ID appears.
    fn read_id_code(&mut self) -> Result<IdCode, io::Error> {
        let mut buf = [0; 32];
        let mut long_buf = Vec::new(); // only allocates for IDs over 32 bytes
        let mut len = 0;
        loop {
            let b = self.read_byte()?;
            if whitespace_byte(b) {
                if len == 0 {
                    continue;
                }
                break;
            }
            if let Some(p) = buf.get_mut(len) {
                *p = b;
            } else {
                if long_buf.is_empty() {
                    long_buf.extend_from_slice(&buf);
                }
                long_buf.push(b);
            }
            len += 1;
        }
        let token = if len <= buf.len() { &buf[..len] } else { &long_buf[..] };

        match IdCode::new(token) {
            Ok(id) if id.is_direct() => return Ok(id),
            Ok(_) | Err(InvalidIdCode::TooLong) => {}
            Err(e) => return Err(self.error(e).into()),
        }
        // TooLong can be reported before every character has been checked.
        if !IdCode::valid_chars(token) {
            return Err(self.error(InvalidIdCode::InvalidChars).into());
        }
        if let Some(&id) = self.long_ids.get(token) {
            return Ok(id);
        }
        let id = IdCode::interned(self.long_ids.len());
        self.long_ids.insert(token.into(), id);
        Ok(id)
    }

    fn begin_simulation_command(&mut self, c: SimulationCommand) -> Result<Command, io::Error> {
        self.simulation_command = Some(c);
        Ok(Command::Begin(c))
    }

    fn parse_timestamp(&mut self) -> Result<Command, io::Error> {
        Ok(Command::Timestamp(self.read_token_parse()?))
    }

    fn parse_scalar(&mut self, initial: u8) -> Result<Command, io::Error> {
        let id = self.read_id_code()?;
        let val = Value::parse(initial).map_err(|e| self.error(e))?;
        Ok(Command::ChangeScalar(id, val))
    }

    fn parse_vector(&mut self) -> Result<Command, io::Error> {
        let mut val = Vec::new();
        loop {
            let bytes = match self.reader.fill_buf() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            // Keep whitespace/EOF handling on the common byte reader so delayed
            // line-number updates and truncated-input diagnostics stay identical.
            if bytes.is_empty() || whitespace_byte(bytes[0]) {
                self.read_byte()?;
                if val.is_empty() { continue; }
                break;
            }
            let length = bytes.iter().position(|&b| whitespace_byte(b)).unwrap_or(bytes.len());
            val.reserve(length);
            let mut invalid = None;
            let mut consumed = length;
            for (index, &byte) in bytes[..length].iter().enumerate() {
                match Value::parse(byte) {
                    Ok(value) => val.push(value),
                    Err(error) => {
                        invalid = Some(error);
                        consumed = index + 1;
                        break;
                    }
                }
            }
            self.reader.consume(consumed);
            if self.end_of_line { self.line += 1; }
            self.end_of_line = false;
            if let Some(error) = invalid { return Err(self.error(error).into()); }
        }
        let id = self.read_id_code()?;
        Ok(Command::ChangeVector(id, val.into()))
    }

    fn parse_real(&mut self) -> Result<Command, io::Error> {
        let val = self.read_token_parse()?;
        let id = self.read_id_code()?;
        Ok(Command::ChangeReal(id, val))
    }

    fn parse_string(&mut self) -> Result<Command, io::Error> {
        let val = self.read_token_string()?;
        let id = self.read_id_code()?;
        Ok(Command::ChangeString(id, val))
    }

    fn parse_scope(
        &mut self,
        scope_type: ScopeType,
        reference: String,
    ) -> Result<Scope, io::Error> {
        use Command::*;
        let mut children = Vec::new();

        loop {
            match self.next() {
                Some(Ok(Upscope)) => break,
                Some(Ok(ScopeDef(tp, id))) => {
                    children.push(ScopeItem::Scope(self.parse_scope(tp, id)?));
                }
                Some(Ok(VarDef(tp, size, id, r, idx))) => {
                    children.push(ScopeItem::Var(Var {
                        var_type: tp,
                        size,
                        code: id,
                        reference: r,
                        index: idx,
                    }));
                }
                Some(Ok(Comment(comment))) => {
                    children.push(ScopeItem::Comment(comment));
                }
                Some(Ok(AttributeBegin(attr_type, subtype, name, arg))) => {
                    children.push(ScopeItem::Attribute(Attribute::new(attr_type, subtype, name, arg)));
                }
                Some(Ok(AttributeEnd)) => children.push(ScopeItem::AttributeEnd),
                Some(Ok(_)) => return Err(self.error(ParseErrorKind::UnexpectedHeaderCommand).into()),
                Some(Err(e)) => return Err(e),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF with open $scope",
                    ))
                }
            }
        }

        Ok(Scope {
            scope_type,
            identifier: reference,
            items: children,
        })
    }

    /// Parses the header of a VCD file into a `Header` struct.
    ///
    /// After returning, the stream has been read just past the
    /// `$enddefinitions` command and can be iterated to obtain the data.
    pub fn parse_header(&mut self) -> Result<Header, io::Error> {
        use Command::*;
        let mut header: Header = Default::default();
        loop {
            match self.next() {
                Some(Ok(Enddefinitions)) => break,
                Some(Ok(Comment(s))) => {
                    header.items.push(ScopeItem::Comment(s));
                }
                Some(Ok(Date(s))) => {
                    header.date = Some(s);
                }
                Some(Ok(Version(s))) => {
                    header.version = Some(s);
                }
                Some(Ok(Timescale(val, unit))) => {
                    header.timescale = Some((val, unit));
                }
                Some(Ok(VarDef(var_type, size, code, reference, index))) => {
                    header.items.push(ScopeItem::Var(Var {
                        var_type,
                        size,
                        code,
                        reference,
                        index,
                    }));
                }
                Some(Ok(ScopeDef(tp, id))) => {
                    header
                        .items
                        .push(ScopeItem::Scope(self.parse_scope(tp, id)?));
                }
                Some(Ok(AttributeBegin(attr_type, subtype, name, arg))) => {
                    header.items.push(ScopeItem::Attribute(Attribute::new(attr_type, subtype, name, arg)));
                }
                Some(Ok(AttributeEnd)) => header.items.push(ScopeItem::AttributeEnd),
                Some(Ok(_)) => return Err(self.error(ParseErrorKind::UnexpectedHeaderCommand).into()),
                Some(Err(e)) => return Err(e),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected end of VCD file before $enddefinitions",
                    ))
                }
            }
        }
        Ok(header)
    }
}

impl<P: io::BufRead> Iterator for Parser<P> {
    type Item = Result<Command, io::Error>;
    fn next(&mut self) -> Option<Result<Command, io::Error>> {
        while let Some(b) = self.read_byte_or_eof().transpose() {
            let b = match b {
                Ok(b) => b,
                Err(e) => return Some(Err(e)),
            };
            match b {
                b' ' | b'\n' | b'\r' | b'\t' => (),
                b'$' => return Some(self.parse_command()),
                b'#' => return Some(self.parse_timestamp()),
                b'0' | b'1' | b'z' | b'Z' | b'x' | b'X' => return Some(self.parse_scalar(b)),
                b'b' | b'B' => return Some(self.parse_vector()),
                b'r' | b'R' => return Some(self.parse_real()),
                b's' | b'S' => return Some(self.parse_string()),
                _ => {
                    return Some(Err(
                        self.error(ParseErrorKind::UnexpectedCharacter).into()
                    ))
                }
            }
        }
        None
    }
}

/// Error from parsing VCD
#[derive(Debug, Clone)]
pub struct ParseError {
    line: u64,
    kind: ParseErrorKind,
}

impl ParseError {
    /// Returns the 1-indexed line number in the VCD file where the error occurred.
    pub fn line(&self) -> u64 { self.line }

    /// Returns an enum value identifying the kind of error.
    pub fn kind(&self) -> &ParseErrorKind { &self.kind }
}

/// Errors that can be encountered while parsing.
#[derive(Debug, Clone)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum ParseErrorKind {
    InvalidUtf8,
    UnexpectedCharacter,
    TokenTooLong,
    ExpectedEndCommand,
    UnmatchedEnd,
    UnknownCommand,
    UnexpectedHeaderCommand,
    ParseIntError(ParseIntError),
    ParseFloatError(ParseFloatError),
    InvalidTimescaleUnit(InvalidTimescaleUnit),
    InvalidScopeType(InvalidScopeType),
    InvalidVarType(InvalidVarType),
    InvalidReferenceIndex(InvalidReferenceIndex),
    InvalidValueChar(InvalidValue),
    InvalidIdCode(InvalidIdCode),
    InvalidAttributeType(InvalidAttributeType),
    InvalidMiscAttributeSubtype(InvalidMiscAttributeSubtype),
}

impl std::error::Error for ParseError {}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at line {}", self.kind, self.line)
    }
}

impl fmt::Display for ParseErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseErrorKind::InvalidUtf8 => write!(f, "invalid UTF-8"),
            ParseErrorKind::UnexpectedCharacter => write!(f, "unexpected character at start of command"),
            ParseErrorKind::TokenTooLong => write!(f, "token too long"),
            ParseErrorKind::ExpectedEndCommand => write!(f, "expected `$end`"),
            ParseErrorKind::UnmatchedEnd => write!(f, "unmatched `$end`"),
            ParseErrorKind::UnknownCommand => write!(f, "unknown command"),
            ParseErrorKind::UnexpectedHeaderCommand => write!(f, "unexpected command in header"),
            ParseErrorKind::ParseIntError(e) => write!(f, "{}", e),
            ParseErrorKind::ParseFloatError(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidTimescaleUnit(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidScopeType(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidVarType(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidReferenceIndex(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidValueChar(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidIdCode(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidAttributeType(e) => write!(f, "{}", e),
            ParseErrorKind::InvalidMiscAttributeSubtype(e) => write!(f, "{}", e),
        }
    }
}

impl From<ParseIntError> for ParseErrorKind {
    fn from(e: ParseIntError) -> Self { ParseErrorKind::ParseIntError(e) }
}

impl From<ParseFloatError> for ParseErrorKind {
    fn from(e: ParseFloatError) -> Self { ParseErrorKind::ParseFloatError(e) }
}

impl From<InvalidScopeType> for ParseErrorKind {
    fn from(e: InvalidScopeType) -> Self { ParseErrorKind::InvalidScopeType(e) }
}

impl From<InvalidVarType> for ParseErrorKind {
    fn from(e: InvalidVarType) -> Self { ParseErrorKind::InvalidVarType(e) }
}

impl From<InvalidTimescaleUnit> for ParseErrorKind {
    fn from(e: InvalidTimescaleUnit) -> Self { ParseErrorKind::InvalidTimescaleUnit(e) }
}

impl From<InvalidReferenceIndex> for ParseErrorKind {
    fn from(e: InvalidReferenceIndex) -> Self { ParseErrorKind::InvalidReferenceIndex(e) }
}

impl From<InvalidIdCode> for ParseErrorKind {
    fn from(e: InvalidIdCode) -> Self { ParseErrorKind::InvalidIdCode(e) }
}

impl From<InvalidValue> for ParseErrorKind {
    fn from(e: InvalidValue) -> Self { ParseErrorKind::InvalidValueChar(e) }
}

impl From<InvalidAttributeType> for ParseErrorKind {
    fn from(e: InvalidAttributeType) -> Self { ParseErrorKind::InvalidAttributeType(e) }
}

impl From<InvalidMiscAttributeSubtype> for ParseErrorKind {
    fn from(e: InvalidMiscAttributeSubtype) -> Self { ParseErrorKind::InvalidMiscAttributeSubtype(e) }
}

impl From<ParseError> for io::Error {
    fn from(e: ParseError) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, e)
    }
}

#[cfg(test)]
mod test {
    use crate::vcd::{
        Command::*, Parser, ReferenceIndex, ScopeItem, ScopeType, SimulationCommand::*,
        TimescaleUnit, Value::*, Var, VarType, Vector, ParseError, ParseErrorKind,
    };

    #[test]
    fn wikipedia_sample() {
        let sample = b"
        $date
        Date text.
        $end
        $version
        VCD generator text.
        $end
        $comment
        Any comment text.
        $end
        $timescale 100 ns $end
        $scope module logic $end
        $var wire 8 # data $end
        $var wire 1 $ data_valid $end
        $var wire 1 % en $end
        $var wire 1 & rx_en $end
        $var wire 1 ' tx_en $end
        $var wire 1 ( empty $end
        $var wire 1 ) underrun $end
        $upscope $end
        $enddefinitions $end
        $dumpvars
        bxxxxxxxx #
        x$
        0%
        x&
        x'
        1(
        0)
        $end
        #0
        b10000001 #
        0$
        1%
        #2211
        0'
        #2296
        b0 #
        1$
        #2302
        0$
        #2303
            ";

        let mut b = Parser::new(&sample[..]);

        let header = b.parse_header().unwrap();
        assert_eq!(header.date, Some("Date text.".to_string()));
        assert_eq!(header.version, Some("VCD generator text.".to_string()));
        assert_eq!(header.timescale, Some((100, TimescaleUnit::NS)));

        assert_eq!(header.items[0], ScopeItem::Comment("Any comment text.".to_string()));

        let scope = match &header.items[1] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        assert_eq!(&scope.identifier[..], "logic");
        assert_eq!(scope.scope_type, ScopeType::Module);

        if let ScopeItem::Var(ref v) = scope.items[0] {
            assert_eq!(v.var_type, VarType::Wire);
            assert_eq!(&v.reference[..], "data");
            assert_eq!(v.size, 8);
        } else {
            panic!("Expected Var, found {:?}", scope.items[0]);
        }

        assert_eq!(header.find_scope(&["logic"]).unwrap(), scope);
        assert_eq!(&header.find_var(&["logic", "data"]).unwrap().reference, "data");

        let expected = &[
            Begin(Dumpvars),
            ChangeVector(2u32.into(), [X, X, X, X, X, X, X, X].into()),
            ChangeScalar(3u32.into(), X),
            ChangeScalar(4u32.into(), V0),
            ChangeScalar(5u32.into(), X),
            ChangeScalar(6u32.into(), X),
            ChangeScalar(7u32.into(), V1),
            ChangeScalar(8u32.into(), V0),
            End(Dumpvars),
            Timestamp(0),
            ChangeVector(2u32.into(), [V1, V0, V0, V0, V0, V0, V0, V1].into()),
            ChangeScalar(3u32.into(), V0),
            ChangeScalar(4u32.into(), V1),
            Timestamp(2211),
            ChangeScalar(6u32.into(), V0),
            Timestamp(2296),
            ChangeVector(2u32.into(), [V0].into()),
            ChangeScalar(3u32.into(), V1),
            Timestamp(2302),
            ChangeScalar(3u32.into(), V0),
            Timestamp(2303),
        ];

        for (i, e) in b.zip(expected.iter()) {
            assert_eq!(&i.unwrap(), e);
        }
    }

    #[test]
    fn name_with_spaces() {
        let sample = b"
$scope module top $end
$var wire 1 ! i_vld [0] $end
$var wire 10 ~ i_data [9:0] $end
$upscope $end
$enddefinitions $end
#0
";
        let mut parser = Parser::new(&sample[..]);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        assert_eq!(&scope.identifier[..], "top");
        assert_eq!(scope.scope_type, ScopeType::Module);

        if let ScopeItem::Var(ref v) = scope.items[0] {
            assert_eq!(v.var_type, VarType::Wire);
            assert_eq!(&v.reference[..], "i_vld");
            assert_eq!(v.index, Some(ReferenceIndex::BitSelect(0)));
            assert_eq!(v.size, 1);
        } else {
            panic!("Expected Var, found {:?}", scope.items[0]);
        }

        if let ScopeItem::Var(ref v) = scope.items[1] {
            assert_eq!(v.var_type, VarType::Wire);
            assert_eq!(&v.reference[..], "i_data");
            assert_eq!(v.index, Some(ReferenceIndex::Range(9, 0)));
            assert_eq!(v.size, 10);
        } else {
            panic!("Expected Var, found {:?}", scope.items[0]);
        }
    }

    #[test]
    fn more_type_examples() {
        let sample = b"
$scope module logic $end
$var integer 32 t smt_step $end
$var event 1 ! smt_clock $end
$upscope $end
$enddefinitions $end
#0
1!
b00000000000000000000000000000000 t
";
        let mut b = Parser::new(&sample[..]);

        let header = b.parse_header().unwrap();
        assert_eq!(header.date, None);
        assert_eq!(header.version, None);
        assert_eq!(header.timescale, None);

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        assert_eq!(&scope.identifier[..], "logic");
        assert_eq!(scope.scope_type, ScopeType::Module);

        if let ScopeItem::Var(ref v) = scope.items[0] {
            assert_eq!(v.var_type, VarType::Integer);
            assert_eq!(&v.reference[..], "smt_step");
            assert_eq!(v.size, 32);
        } else {
            panic!("Expected Var, found {:?}", scope.items[0]);
        }

        let expected = &[
            Timestamp(0),
            ChangeScalar(0u32.into(), V1),
            ChangeVector(83u32.into(), [V0; 32].into()),
        ];

        for (i, e) in b.zip(expected.iter()) {
            assert_eq!(&i.unwrap(), e);
        }
    }

    #[test]
    fn symbiyosys_example() {
        let sample = b"
$var integer 32 t smt_step $end
$var event 1 ! smt_clock $end
$scope module queue $end
$var wire 8 n11 buffer<0> $end
$var wire 1 n0 i_clk $end
$var wire 8 n1 i_data $end
$var wire 1 n2 i_read_enable $end
$var wire 1 n3 i_reset_n $end
$var wire 1 n4 i_write_enable $end
$var wire 1 n5 matches $end
$var wire 8 n6 o_data $end
$var wire 1 n7 o_empty $end
$var wire 1 n8 o_full $end
$var wire 5 n9 r_ptr $end
$var wire 5 n10 w_ptr $end
$upscope $end
$enddefinitions $end
#0
1!
b00000000000000000000000000000000 t
b1 n0
b00000000 n1
b0 n2
b0 n3
b0 n4
b1 n5
b00000000 n6
b1 n7
b0 n8
b00000 n9
b00000 n10
b00000000 n11
#5
b0 n0
#10
1!
b00000000000000000000000000000001 t
b1 n0
b00000000 n1
b0 n2
b0 n3
b0 n4
b1 n5
b00000000 n6
b1 n7
b0 n8
b00000 n9
b00000 n10
b00000000 n11
#15
b0 n0
#20
1!
b00000000000000000000000000000010 t
b1 n0
";

        let mut b = Parser::new(&sample[..]);

        let header = b.parse_header().unwrap();
        assert_eq!(header.date, None);
        assert_eq!(header.version, None);
        assert_eq!(header.timescale, None);

        assert_eq!(header.items.len(), 3);

        assert_eq!(
            header.items[0],
            ScopeItem::Var(Var {
                var_type: VarType::Integer,
                size: 32,
                code: 83u32.into(),
                reference: "smt_step".into(),
                index: None,
            })
        );
        assert_eq!(
            header.items[1],
            ScopeItem::Var(Var {
                var_type: VarType::Event,
                size: 1,
                code: 0u32.into(),
                reference: "smt_clock".into(),
                index: None,
            })
        );

        let scope = match &header.items[2] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        assert_eq!(&scope.identifier[..], "queue");
        assert_eq!(scope.scope_type, ScopeType::Module);

        if let ScopeItem::Var(ref v) = scope.items[0] {
            assert_eq!(v.var_type, VarType::Wire);
            assert_eq!(&v.reference[..], "buffer<0>");
            assert_eq!(v.size, 8);
        } else {
            panic!("Expected Var, found {:?}", scope.items[0]);
        }

        assert_eq!(&header.find_var(&["smt_clock"]).unwrap().reference, "smt_clock");
        assert_eq!(&header.find_var(&["queue", "o_data"]).unwrap().reference, "o_data");

        let expected = &[
            Timestamp(0),
            ChangeScalar(0u32.into(), V1),
            ChangeVector(83u32.into(), Vector::zeros(32)),
            ChangeVector(1581u32.into(), [V1].into()),
            ChangeVector(1675u32.into(), [V0, V0, V0, V0, V0, V0, V0, V0].into()),
            ChangeVector(1769u32.into(), [V0].into()),
            ChangeVector(1863u32.into(), [V0].into()),
            ChangeVector(1957u32.into(), [V0].into()),
            ChangeVector(2051u32.into(), [V1].into()),
            ChangeVector(2145u32.into(), [V0, V0, V0, V0, V0, V0, V0, V0].into()),
            ChangeVector(2239u32.into(), [V1].into()),
            ChangeVector(2333u32.into(), [V0].into()),
            ChangeVector(2427u32.into(), [V0, V0, V0, V0, V0].into()),
            ChangeVector(143051u32.into(), [V0, V0, V0, V0, V0].into()),
            ChangeVector(151887u32.into(), [V0, V0, V0, V0, V0, V0, V0, V0].into()),
            Timestamp(5),
            ChangeVector(1581u32.into(), [V0].into()),
            Timestamp(10),
            ChangeScalar(0u32.into(), V1),
            ChangeVector(
                83u32.into(),
                [
                    V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0,
                    V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V1,
                ].into(),
            ),
            ChangeVector(1581u32.into(), [V1].into()),
            ChangeVector(1675u32.into(), [V0, V0, V0, V0, V0, V0, V0, V0].into()),
            ChangeVector(1769u32.into(), [V0].into()),
            ChangeVector(1863u32.into(), [V0].into()),
            ChangeVector(1957u32.into(), [V0].into()),
            ChangeVector(2051u32.into(), [V1].into()),
            ChangeVector(2145u32.into(), [V0, V0, V0, V0, V0, V0, V0, V0].into()),
            ChangeVector(2239u32.into(), [V1].into()),
            ChangeVector(2333u32.into(), [V0].into()),
            ChangeVector(2427u32.into(), [V0, V0, V0, V0, V0].into()),
            ChangeVector(143051u32.into(), [V0, V0, V0, V0, V0].into()),
            ChangeVector(151887u32.into(), [V0, V0, V0, V0, V0, V0, V0, V0].into()),
            Timestamp(15),
            ChangeVector(1581u32.into(), [V0].into()),
            Timestamp(20),
            ChangeScalar(0u32.into(), V1),
            ChangeVector(
                83u32.into(),
                [
                    V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V0,
                    V0, V0, V0, V0, V0, V0, V0, V0, V0, V0, V1, V0,
                ].into(),
            ),
            ChangeVector(1581u32.into(), [V1].into()),
        ];

        for (i, e) in b.zip(expected.iter()) {
            assert_eq!(&i.unwrap(), e);
        }
    }


    #[test]
    fn comment_in_scope() {
        let sample = b"
        $date
        Date text.
        $end
        $version
        VCD generator text.
        $end
        $comment
        Any comment text.
        $end
        $timescale 100 ns $end
        $scope module logic $end
        $var wire 8 # data $end
        $var wire 1 $ data_valid $end
        $var wire 1 % en $end
        $comment test comment please ignore! $end
        $var wire 1 & rx_en $end
        $var wire 1 ' tx_en $end
        $var wire 1 ( empty $end
        $var wire 1 ) underrun $end
        $comment foo is not handled $end
        $upscope $end
        $enddefinitions $end
        $dumpvars
        bxxxxxxxx #
        x$
        0%
        x&
        x'
        1(
        0)
        $end
        #0
        b10000001 #
        0$
        1%
        #2211
        0'
        #2296
        b0 #
        1$
        #2302
        0$
        #2303
            ";

        let mut b = Parser::new(&sample[..]);

        let header = b.parse_header().unwrap();
        assert_eq!(&header.items[0], &ScopeItem::Comment("Any comment text.".to_string()));
        assert_eq!(header.date, Some("Date text.".to_string()));
        assert_eq!(header.version, Some("VCD generator text.".to_string()));
        assert_eq!(header.timescale, Some((100, TimescaleUnit::NS)));

        assert_eq!(header.items.len(), 2);

        let scope = match &header.items[1] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        assert_eq!(&scope.identifier[..], "logic");
        assert_eq!(scope.scope_type, ScopeType::Module);

        if let ScopeItem::Var(ref v) = scope.items[0] {
            assert_eq!(v.var_type, VarType::Wire);
            assert_eq!(&v.reference[..], "data");
            assert_eq!(v.size, 8);
        } else {
            panic!("Expected Var, found {:?}", scope.items[0]);
        }

        if let ScopeItem::Comment(_) = scope.items[3] {
        } else {
            panic!("Expected Comment, found {:?}", scope.items[3]);
        }

        if let ScopeItem::Comment(_) = scope.items[8] {
        } else {
            panic!("Expected Comment, found {:?}", scope.items[8]);
        }


        let expected = &[
            Begin(Dumpvars),
            ChangeVector(2u32.into(), [X, X, X, X, X, X, X, X].into()),
            ChangeScalar(3u32.into(), X),
            ChangeScalar(4u32.into(), V0),
            ChangeScalar(5u32.into(), X),
            ChangeScalar(6u32.into(), X),
            ChangeScalar(7u32.into(), V1),
            ChangeScalar(8u32.into(), V0),
            End(Dumpvars),
            Timestamp(0),
            ChangeVector(2u32.into(), [V1, V0, V0, V0, V0, V0, V0, V1].into()),
            ChangeScalar(3u32.into(), V0),
            ChangeScalar(4u32.into(), V1),
            Timestamp(2211),
            ChangeScalar(6u32.into(), V0),
            Timestamp(2296),
            ChangeVector(2u32.into(), [V0].into()),
            ChangeScalar(3u32.into(), V1),
            Timestamp(2302),
            ChangeScalar(3u32.into(), V0),
            Timestamp(2303),
        ];

        for (i, e) in b.zip(expected.iter()) {
            assert_eq!(&i.unwrap(), e);
        }
    }

    #[test]
    fn test_err_in_header() {
        let text = b"
        $timescale 100 ns $end
        $scope module logic $end
        $var invalid 1 $ x $end
        ";

        let err = Parser::new(&text[..]).parse_header().unwrap_err();
        let err: Box<ParseError> = err.into_inner().unwrap().downcast().unwrap();
        assert!(matches!(err.kind, ParseErrorKind::InvalidVarType(..)));
        assert_eq!(err.line(), 4);
    }

    #[test]
    fn test_err_in_data() {
        let text = b"
        $timescale 100 ns $end
        $scope module logic $end
        $var wire 1 $ x $end
        $upscope $end
        $enddefinitions $end
        n$
        x$
        ";

        let err = Parser::new(&text[..]).find_map(|f| f.err()).unwrap();
        let err: Box<ParseError> = err.into_inner().unwrap().downcast().unwrap();
        assert!(matches!(err.kind, ParseErrorKind::UnexpectedCharacter), "{:?}", err);
        assert_eq!(err.line(), 7);
    }

    #[test]
    fn gtkwave_extended_scope_types() {
        let sample = b"
$scope generate gen0 $end
$scope struct s0 $end
$var wire 1 ! x $end
$upscope $end
$scope vhdl_architecture arch $end
$var wire 1 \" y $end
$upscope $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };
        assert_eq!(scope.scope_type, ScopeType::Generate);
        assert_eq!(scope.identifier, "gen0");

        let inner = match &scope.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };
        assert_eq!(inner.scope_type, ScopeType::Struct);
        assert_eq!(inner.identifier, "s0");

        let vhdl = match &scope.items[1] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };
        assert_eq!(vhdl.scope_type, ScopeType::VhdlArchitecture);
    }

    #[test]
    fn gtkwave_extended_var_types() {
        let sample = b"
$scope module top $end
$var port 8 ! data $end
$var bit 1 \" flag $end
$var logic 4 # addr $end
$var int 32 $ count $end
$var shortint 16 % sval $end
$var longint 64 & lval $end
$var byte 8 ' bval $end
$var enum 3 ( state $end
$var shortreal 32 ) fval $end
$var realtime 64 * rt $end
$var sparray 1 + sp $end
$var real_parameter 64 , rp $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        let types = [
            VarType::Port, VarType::Bit, VarType::Logic, VarType::Int,
            VarType::ShortInt, VarType::LongInt, VarType::Byte,
            VarType::Enum, VarType::ShortReal, VarType::RealTime,
            VarType::SparseArray, VarType::RealParameter,
        ];
        for (i, expected_type) in types.iter().enumerate() {
            if let ScopeItem::Var(ref v) = scope.items[i] {
                assert_eq!(v.var_type, *expected_type, "var {} mismatch", i);
            } else {
                panic!("Expected Var at index {}, found {:?}", i, scope.items[i]);
            }
        }
    }

    #[test]
    fn gtkwave_extensions_rejected_when_disabled() {
        let sample = b"
$scope generate gen0 $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let err = Parser::new(&sample[..]).parse_header().unwrap_err();
        let err: Box<ParseError> = err.into_inner().unwrap().downcast().unwrap();
        assert!(matches!(err.kind, ParseErrorKind::InvalidScopeType(..)));
    }

    #[test]
    fn gtkwave_attrbegin_rejected_when_disabled() {
        let sample = b"
$attrbegin misc 01 envname 42 $end
$enddefinitions $end
";
        let err = Parser::new(&sample[..]).parse_header().unwrap_err();
        let err: Box<ParseError> = err.into_inner().unwrap().downcast().unwrap();
        assert!(matches!(err.kind, ParseErrorKind::UnknownCommand));
    }

    #[test]
    fn gtkwave_attribute_misc() {
        use crate::vcd::AttributeType;

        let sample = b"
$scope module top $end
$attrbegin misc 01 MY_ENV_VAR 42 $end
$attrbegin misc 02 vhdl_type_name 7 $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        assert_eq!(scope.items.len(), 3);

        match &scope.items[0] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Misc);
                assert_eq!(a.subtype, "01");
                assert_eq!(a.name, "MY_ENV_VAR");
                assert_eq!(a.arg, 42);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }

        match &scope.items[1] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Misc);
                assert_eq!(a.subtype, "02");
                assert_eq!(a.name, "vhdl_type_name");
                assert_eq!(a.arg, 7);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }
    }

    #[test]
    fn gtkwave_attribute_array_enum_pack() {
        use crate::vcd::AttributeType;

        let sample = b"
$scope module top $end
$attrbegin array unpacked arr_name 0 $end
$attrbegin enum integer enum_name 1 $end
$attrbegin class packed cls_name 2 $end
$attrbegin pack none pk_name 3 $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        // array
        match &scope.items[0] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Array);
                assert_eq!(a.subtype, "unpacked");
                assert_eq!(a.name, "arr_name");
                assert_eq!(a.arg, 0);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }

        // enum
        match &scope.items[1] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Enum);
                assert_eq!(a.subtype, "integer");
                assert_eq!(a.name, "enum_name");
                assert_eq!(a.arg, 1);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }

        // class (Pack)
        match &scope.items[2] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Pack);
                assert_eq!(a.subtype, "packed");
                assert_eq!(a.name, "cls_name");
                assert_eq!(a.arg, 2);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }

        // pack (also Pack)
        match &scope.items[3] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Pack);
                assert_eq!(a.subtype, "none");
                assert_eq!(a.name, "pk_name");
                assert_eq!(a.arg, 3);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }
    }

    #[test]
    fn gtkwave_unknown_attribute_ignored() {
        let sample = b"
$scope module top $end
$attrbegin unknown_type foo bar 0 $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true)
            .with_ignore_unknown_attributes(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        // The unknown attribute should have been skipped
        assert_eq!(scope.items.len(), 1);
        assert!(matches!(&scope.items[0], ScopeItem::Var(..)));
    }

    #[test]
    fn gtkwave_unknown_attribute_errors() {
        let sample = b"
$scope module top $end
$attrbegin unknown_type foo bar 0 $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let err = Parser::new(&sample[..])
            .with_gtkwave_extensions(true)
            .with_ignore_unknown_attributes(false)
            .parse_header()
            .unwrap_err();
        let err: Box<ParseError> = err.into_inner().unwrap().downcast().unwrap();
        assert!(matches!(err.kind, ParseErrorKind::InvalidAttributeType(..)));
    }

    #[test]
    fn gtkwave_unknown_misc_subtype_ignored() {
        let sample = b"
$scope module top $end
$attrbegin misc ff some_name 0 $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true)
            .with_ignore_unknown_attributes(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        // Unknown misc subtype "ff" with ignore_unknown_attributes should still parse
        // (it's stored as-is since only the type-level is validated before skip)
        // Actually, misc subtype validation happens after attr_type is resolved,
        // so with ignore_unknown_attributes=true, we accept it.
        // The attribute is stored with the raw subtype string.
        assert_eq!(scope.items.len(), 2);
    }

    #[test]
    fn gtkwave_unknown_misc_subtype_errors() {
        let sample = b"
$scope module top $end
$attrbegin misc ff some_name 0 $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let err = Parser::new(&sample[..])
            .with_gtkwave_extensions(true)
            .with_ignore_unknown_attributes(false)
            .parse_header()
            .unwrap_err();
        let err: Box<ParseError> = err.into_inner().unwrap().downcast().unwrap();
        assert!(matches!(err.kind, ParseErrorKind::InvalidMiscAttributeSubtype(..)));
    }

    #[test]
    fn gtkwave_attrend() {
        let sample = b"
$scope module top $end
$attrbegin misc 01 env 0 $end
$attrend $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        // Preserve attribute boundaries so writing the header is lossless.
        assert_eq!(scope.items.len(), 3);
        assert!(matches!(&scope.items[0], ScopeItem::Attribute(..)));
        assert!(matches!(&scope.items[1], ScopeItem::AttributeEnd));
        assert!(matches!(&scope.items[2], ScopeItem::Var(..)));
        let mut output = Vec::new();
        crate::vcd::Writer::new(&mut output).header(&header).unwrap();
        assert!(String::from_utf8(output).unwrap().contains("$attrend $end"));
    }

    #[test]
    fn gtkwave_attribute_top_level() {
        use crate::vcd::AttributeType;

        let sample = b"
$attrbegin misc 03 /path/to/file 1 $end
$scope module top $end
$var wire 1 ! x $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        assert_eq!(header.items.len(), 2);
        match &header.items[0] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Misc);
                assert_eq!(a.subtype, "03");
                assert_eq!(a.name, "/path/to/file");
                assert_eq!(a.arg, 1);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }
    }

    #[test]
    fn gtkwave_roundtrip() {
        use crate::vcd::AttributeType;

        let sample = b"
$scope generate gen0 $end
$attrbegin misc 01 MY_ENV 42 $end
$attrbegin array unpacked arr 0 $end
$var bit 1 ! flag $end
$scope vhdl_record rec $end
$var logic 4 \" addr $end
$upscope $end
$upscope $end
$enddefinitions $end
";
        // Parse
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        // Write
        let mut buf = Vec::new();
        {
            let mut writer = crate::vcd::Writer::new(&mut buf);
            writer.header(&header).unwrap();
        }

        // Re-parse
        let mut parser2 = Parser::new(&buf[..])
            .with_gtkwave_extensions(true);
        let header2 = parser2.parse_header().unwrap();

        // Compare
        let scope = match &header2.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };
        assert_eq!(scope.scope_type, ScopeType::Generate);
        assert_eq!(scope.identifier, "gen0");

        match &scope.items[0] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Misc);
                assert_eq!(a.subtype, "01");
                assert_eq!(a.name, "MY_ENV");
                assert_eq!(a.arg, 42);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }

        match &scope.items[1] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Array);
                assert_eq!(a.subtype, "unpacked");
                assert_eq!(a.name, "arr");
                assert_eq!(a.arg, 0);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }

        if let ScopeItem::Var(ref v) = scope.items[2] {
            assert_eq!(v.var_type, VarType::Bit);
            assert_eq!(v.reference, "flag");
        } else {
            panic!("Expected Var");
        }

        let inner = match &scope.items[3] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };
        assert_eq!(inner.scope_type, ScopeType::VhdlRecord);

        if let ScopeItem::Var(ref v) = inner.items[0] {
            assert_eq!(v.var_type, VarType::Logic);
            assert_eq!(v.reference, "addr");
        } else {
            panic!("Expected Var");
        }
    }

    #[test]
    fn gtkwave_all_scope_types_roundtrip() {
        let scope_types = [
            "generate", "struct", "union", "class", "interface", "package",
            "program", "vhdl_architecture", "vhdl_procedure", "vhdl_function",
            "vhdl_record", "vhdl_process", "vhdl_block", "vhdl_for_generate",
            "vhdl_if_generate", "vhdl_generate", "vhdl_package", "sv_array",
        ];

        for st in &scope_types {
            let input = format!(
                "$scope {} test $end\n$var wire 1 ! x $end\n$upscope $end\n$enddefinitions $end\n",
                st
            );
            let mut parser = Parser::new(input.as_bytes())
                .with_gtkwave_extensions(true);
            let header = parser.parse_header().unwrap();

            let scope = match &header.items[0] {
                ScopeItem::Scope(sc) => sc,
                x => panic!("Expected Scope for {}, found {:?}", st, x),
            };

            // Verify Display round-trips
            assert_eq!(format!("{}", scope.scope_type), *st);
        }
    }

    #[test]
    fn gtkwave_all_var_types_roundtrip() {
        let var_types = [
            "port", "sparray", "realtime", "bit", "logic", "int",
            "shortint", "longint", "byte", "enum", "shortreal", "real_parameter",
        ];

        for vt in &var_types {
            let input = format!(
                "$scope module top $end\n$var {} 1 ! x $end\n$upscope $end\n$enddefinitions $end\n",
                vt
            );
            let mut parser = Parser::new(input.as_bytes())
                .with_gtkwave_extensions(true);
            let header = parser.parse_header().unwrap();

            let scope = match &header.items[0] {
                ScopeItem::Scope(sc) => sc,
                x => panic!("Expected Scope for var type {}, found {:?}", vt, x),
            };

            if let ScopeItem::Var(ref v) = scope.items[0] {
                assert_eq!(format!("{}", v.var_type), *vt);
            } else {
                panic!("Expected Var for var type {}", vt);
            }
        }
    }

    #[test]
    fn gtkwave_enum_table_attribute() {
        use crate::vcd::AttributeType;

        let sample = b"
$scope module top $end
$attrbegin misc 07 my_enum 3 val0 val1 val2 0 1 2 42 $end
$var enum 2 ! state $end
$upscope $end
$enddefinitions $end
";
        let mut parser = Parser::new(&sample[..])
            .with_gtkwave_extensions(true);
        let header = parser.parse_header().unwrap();

        let scope = match &header.items[0] {
            ScopeItem::Scope(sc) => sc,
            x => panic!("Expected Scope, found {:?}", x),
        };

        match &scope.items[0] {
            ScopeItem::Attribute(a) => {
                assert_eq!(a.attr_type, AttributeType::Misc);
                assert_eq!(a.subtype, "07");
                // name collects all tokens except the last (which is arg)
                assert_eq!(a.name, "my_enum 3 val0 val1 val2 0 1 2");
                assert_eq!(a.arg, 42);
            }
            x => panic!("Expected Attribute, found {:?}", x),
        }
    }
}

#[test]
fn vector_scanning_handles_small_buffers_and_whitespace() {
    let input = b"b\n 01XZ !\n#10\nb1 \"\n";
    let expected = vec![
        Command::ChangeVector(super::IdCode::from(0u32), "01xz".parse().unwrap()),
        Command::Timestamp(10),
        Command::ChangeVector(super::IdCode::from(1u32), "1".parse().unwrap()),
    ];
    for capacity in 1..=16 {
        let reader = std::io::BufReader::with_capacity(capacity, input.as_slice());
        let actual = Parser::new(reader).collect::<io::Result<Vec<_>>>().unwrap();
        assert_eq!(actual, expected, "buffer capacity {capacity}");
    }
}

#[test]
fn vector_scanning_preserves_invalid_value_lines_and_eof_errors() {
    for capacity in 1..=16 {
        let reader = std::io::BufReader::with_capacity(capacity, b"b\n01Q !\n".as_slice());
        let error = Parser::new(reader).next().unwrap().unwrap_err();
        let error = error.get_ref().unwrap().downcast_ref::<ParseError>().unwrap();
        assert_eq!(error.line(), 2, "buffer capacity {capacity}");
        for truncated in [b"b01".as_slice(), b"b\n", b"b01 "] {
            let reader = std::io::BufReader::with_capacity(capacity, truncated);
            let error = Parser::new(reader).next().unwrap().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        }
    }
}

#[test]
fn long_id_codes_are_interned_consistently() {
    let long = "top.u_core.u_lsu.load_store_unit_valid_q"; // longer than any token buffer
    let input = format!(
        "$var wire 1 hbi_data__dec a $end\n\
         $var wire 1 {long} b $end\n\
         $var wire 1 n999999999 c $end\n\
         $var wire 1 ! d $end\n\
         $enddefinitions $end\n\
         1hbi_data__dec\n0{long}\nb1 n999999999\nr1.5 hbi_data__dec\nsx {long}\n0!\n"
    );
    let commands = Parser::new(input.as_bytes()).collect::<io::Result<Vec<_>>>().unwrap();
    let var_code = |i: usize| match &commands[i] {
        Command::VarDef(_, _, code, _, _) => *code,
        other => panic!("expected VarDef, got {other:?}"),
    };
    let (a, b, c, d) = (var_code(0), var_code(1), var_code(2), var_code(3));
    // Short IDs keep their direct encoding.
    assert_eq!(d, super::IdCode::from(0u32));
    // Each long ID gets its own code, distinct from every directly encoded one.
    // "n999999999" fits in a u64, but only in the range reserved for interning.
    assert!(!"n999999999".parse::<super::IdCode>().unwrap().is_direct());
    for x in [a, b, c] {
        assert!(!x.is_direct());
    }
    assert!(a != b && b != c && a != c);
    assert_eq!(
        commands[5..],
        [
            Command::ChangeScalar(a, super::Value::V1),
            Command::ChangeScalar(b, super::Value::V0),
            Command::ChangeVector(c, "1".parse().unwrap()),
            Command::ChangeReal(a, 1.5),
            Command::ChangeString(b, "x".to_string()),
            Command::ChangeScalar(d, super::Value::V0),
        ]
    );
}

#[test]
fn long_id_codes_still_reject_invalid_characters() {
    // 13 characters overflow the direct encoding before the space-free but
    // non-printable byte at the start is reached.
    let error = Parser::new(b"1\x7fbcdefghijklm\n".as_slice()).next().unwrap().unwrap_err();
    let error = error.get_ref().unwrap().downcast_ref::<ParseError>().unwrap();
    assert!(
        matches!(error.kind(), ParseErrorKind::InvalidIdCode(super::InvalidIdCode::InvalidChars)),
        "{error:?}"
    );
}
