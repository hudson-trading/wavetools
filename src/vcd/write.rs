use std::io;

use super::{
    Attribute, AttributeType, Command, Header, IdCode, ReferenceIndex, Scope, ScopeItem,
    ScopeType, SimulationCommand, TimescaleUnit, Value, Var, VarType,
};

/// Struct wrapping an [`std::io::Write`] with methods for writing VCD commands and data.
/// 
/// ## Example
/// ```ignore
/// # use std::error::Error;
/// # fn main() -> Result<(), Box<dyn Error>> {
/// use std::{fs::File, io::BufWriter};
/// use vcd::{Value, TimescaleUnit};
///
/// let mut writer = vcd::Writer::new(BufWriter::new(File::create("test.vcd")?));
///
/// writer.timescale(1, TimescaleUnit::US)?;
/// writer.add_module("top")?;
/// let clock = writer.add_wire(1, "clock")?;
/// writer.upscope()?;
/// writer.enddefinitions()?;
///
/// let mut t = 0;
/// while t < 100 {
///     writer.timestamp(t)?;
///     writer.change_scalar(clock, Value::V0)?;
///     t += 2;
///
///     writer.timestamp(t)?;
///     writer.change_scalar(clock, Value::V1)?;
///     t += 2;
/// }
/// # Ok(()) }
/// ```
pub struct Writer<W: io::Write> {
    writer: W,
    next_id_code: IdCode,
    scope_depth: usize,
}

impl<W: io::Write> Writer<W> {
    /// Creates a Writer wrapping an [`io::Write`].
    ///
    /// ```ignore
    /// let mut buf = Vec::new();
    /// let mut vcd = vcd::Writer::new(&mut buf);
    /// ```
    pub fn new(writer: W) -> Writer<W> {
        Writer {
            writer,
            next_id_code: IdCode::first(),
            scope_depth: 0,
        }
    }

    /// Get the wrapped [`io::Write`].
    pub fn writer(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Flush the wrapped [`io::Write`].
    pub fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }

    /// Writes a complete header with the fields from a [`Header`] struct from the parser.
    pub fn header(&mut self, h: &Header) -> io::Result<()> {
        if let Some(ref s) = h.date {
            self.date(s)?;
        }
        if let Some(ref s) = h.version {
            self.version(s)?;
        }
        if let Some((v, u)) = h.timescale {
            self.timescale(v, u)?;
        }
        for i in &h.items {
            match *i {
                ScopeItem::Var(ref v) => self.var(v)?,
                ScopeItem::Scope(ref s) => self.scope(s)?,
                ScopeItem::Comment(ref c) => self.comment(c)?,
                ScopeItem::Attribute(ref a) => self.attribute(a)?,
                ScopeItem::AttributeEnd => self.attribute_end()?,
            }
        }
        self.enddefinitions()
    }

    /// Writes a `$comment` command.
    pub fn comment(&mut self, v: &str) -> io::Result<()> {
        writeln!(self.writer, "$comment\n    {}\n$end", v)
    }

    /// Writes a `$date` command.
    pub fn date(&mut self, v: &str) -> io::Result<()> {
        writeln!(self.writer, "$date\n{}\n$end", v.trim())
    }

    /// Writes a `$version` command.
    pub fn version(&mut self, v: &str) -> io::Result<()> {
        writeln!(self.writer, "$version\n{}\n$end", v.trim())
    }

    /// Writes a `$timescale` command.
    pub fn timescale(&mut self, ts: u32, unit: TimescaleUnit) -> io::Result<()> {
        writeln!(self.writer, "$timescale\n{}{}\n$end", ts, unit)
    }

    // GTKWave/Verilator use one space per hierarchy level, starting at one.
    fn indent(&mut self) -> io::Result<()> {
        write!(self.writer, "{:width$}", "", width = self.scope_depth + 1)
    }

    /// Writes a `$scope` command.
    pub fn scope_def(&mut self, t: ScopeType, i: &str) -> io::Result<()> {
        self.indent()?;
        self.scope_depth += 1;
        writeln!(self.writer, "$scope {} {} $end", t, i)
    }

    /// Writes a `$scope` command for a module.
    ///
    /// Convenience wrapper around [`Writer::scope_def`].
    pub fn add_module(&mut self, identifier: &str) -> io::Result<()> {
        self.scope_def(ScopeType::Module, identifier)
    }

    /// Writes an `$upscope` command.
    pub fn upscope(&mut self) -> io::Result<()> {
        debug_assert!(
            self.scope_depth > 0,
            "Generating invalid VCD: upscope without a matching scope"
        );
        self.scope_depth -= 1;
        self.indent()?;
        writeln!(self.writer, "$upscope $end")
    }

    /// Writes a `$scope` command, a series of `$var` commands, and an
    /// `$upscope` commands from a [`Scope`] structure from the parser.
    pub fn scope(&mut self, s: &Scope) -> io::Result<()> {
        self.scope_def(s.scope_type, &s.identifier[..])?;
        for i in &s.items {
            match *i {
                ScopeItem::Var(ref v) => self.var(v)?,
                ScopeItem::Scope(ref s) => self.scope(s)?,
                ScopeItem::Comment(ref c) => self.comment(c)?,
                ScopeItem::Attribute(ref a) => self.attribute(a)?,
                ScopeItem::AttributeEnd => self.attribute_end()?,
            }
        }
        self.upscope()
    }

    /// Writes a `$var` command with a specified id.
    pub fn var_def(
        &mut self,
        var_type: VarType,
        width: u32,
        id: IdCode,
        reference: &str,
        index: Option<ReferenceIndex>,
    ) -> io::Result<()> {
        if id >= self.next_id_code {
            self.next_id_code = id.next();
        }
        self.indent()?;
        match index {
            Some(idx) => writeln!(
                self.writer,
                "$var {} {} {} {} {} $end",
                var_type, width, id, reference, idx
            ),
            None => writeln!(
                self.writer,
                "$var {} {} {} {} $end",
                var_type, width, id, reference
            ),
        }
    }

    /// Writes a `$var` command with the next available ID, returning the assigned ID.
    ///
    /// Convenience wrapper around [`Writer::var_def`].
    pub fn add_var(
        &mut self,
        var_type: VarType,
        width: u32,
        reference: &str,
        index: Option<ReferenceIndex>,
    ) -> io::Result<IdCode> {
        let id = self.next_id_code.clone();
        self.var_def(var_type, width, id.clone(), reference, index)?;
        Ok(id)
    }

    /// Adds a `$var` for a wire with the next available ID, returning the assigned ID.
    ///
    /// Convenience wrapper around [`Writer::add_var`].
    pub fn add_wire(&mut self, width: u32, reference: &str) -> io::Result<IdCode> {
        self.add_var(VarType::Wire, width, reference, None)
    }

    /// Writes a `$var` command from a [`Var`] structure from the parser.
    pub fn var(&mut self, v: &Var) -> io::Result<()> {
        self.var_def(v.var_type, v.size, v.code.clone(), &v.reference[..], v.index)
    }

    /// Writes a `$enddefinitions` command to end the header.
    pub fn enddefinitions(&mut self) -> io::Result<()> {
        debug_assert!(
            self.scope_depth == 0,
            "Generating invalid VCD: {} scopes must be closed with $upscope before $enddefinitions",
            self.scope_depth
        );
        writeln!(self.writer, "$enddefinitions $end")
    }

    /// Writes a `#xxx` timestamp.
    pub fn timestamp(&mut self, ts: u64) -> io::Result<()> {
        writeln!(self.writer, "#{}", ts)
    }

    /// Writes a change to a scalar variable.
    pub fn change_scalar<V: Into<Value>>(&mut self, id: IdCode, v: V) -> io::Result<()> {
        writeln!(self.writer, "{}{}", v.into(), id)
    }

    /// Writes a change to a vector variable.
    pub fn change_vector(&mut self, id: IdCode, v: impl IntoIterator<Item=Value>) -> io::Result<()> {
        write!(self.writer, "b")?;
        for i in v {
            write!(self.writer, "{}", i)?
        }
        writeln!(self.writer, " {}", id)
    }

    /// Writes a nonempty vector of ASCII four-state values without allocating.
    /// Uppercase X/Z are normalized; invalid values are rejected before writing.
    pub fn change_vector_bytes(&mut self, id: IdCode, value: &[u8]) -> io::Result<()> {
        if value.is_empty() || !value.iter().all(|b| matches!(b, b'0' | b'1' | b'x' | b'z' | b'X' | b'Z')) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid four-state vector"));
        }
        self.writer.write_all(b"b")?;
        if value.iter().any(u8::is_ascii_uppercase) {
            for byte in value {
                self.writer.write_all(&[byte.to_ascii_lowercase()])?;
            }
        } else {
            self.writer.write_all(value)?;
        }
        writeln!(self.writer, " {}", id)
    }

    /// Writes a change to a real variable.
    pub fn change_real(&mut self, id: IdCode, v: f64) -> io::Result<()> {
        // `{}` never uses an exponent, so very large or small values would
        // exceed the parser's token length.
        if v == 0.0 || (1e-5..1e16).contains(&v.abs()) {
            writeln!(self.writer, "r{} {}", v, id)
        } else {
            writeln!(self.writer, "r{:e} {}", v, id)
        }
    }

    /// Writes a change to a string variable.
    pub fn change_string(&mut self, id: IdCode, v: &str) -> io::Result<()> {
        writeln!(self.writer, "s{} {}", v, id)
    }

    /// Writes the beginning of a simulation command.
    pub fn begin(&mut self, c: SimulationCommand) -> io::Result<()> {
        writeln!(self.writer, "${}", c)
    }

    /// Writes an `$end` to end a simulation command.
    pub fn end(&mut self) -> io::Result<()> {
        writeln!(self.writer, "$end")
    }

    /// Writes a `$attrbegin` command (GTKWave/FST extension).
    pub fn attribute_begin(
        &mut self,
        attr_type: AttributeType,
        subtype: &str,
        name: &str,
        arg: i64,
    ) -> io::Result<()> {
        self.indent()?;
        if name.is_empty() {
            writeln!(self.writer, "$attrbegin {} {} {} $end", attr_type, subtype, arg)
        } else {
            writeln!(self.writer, "$attrbegin {} {} {} {} $end", attr_type, subtype, name, arg)
        }
    }

    /// Writes a `$attrend` command (GTKWave/FST extension).
    pub fn attribute_end(&mut self) -> io::Result<()> {
        self.indent()?;
        writeln!(self.writer, "$attrend $end")
    }

    /// Writes an [`Attribute`] from the parser.
    pub fn attribute(&mut self, a: &Attribute) -> io::Result<()> {
        self.attribute_begin(a.attr_type, &a.subtype, &a.name, a.arg)
    }

    /// Writes a command from a [`Command`] enum as parsed by the parser.
    pub fn command(&mut self, c: &Command) -> io::Result<()> {
        use Command::*;
        match c {
            Comment(ref c) => self.comment(&c[..]),
            Date(ref c) => self.date(&c[..]),
            Version(ref c) => self.version(&c[..]),
            Timescale(v, u) => self.timescale(*v, *u),
            ScopeDef(t, ref i) => self.scope_def(*t, &i[..]),
            Upscope => self.upscope(),
            VarDef(t, s, i, ref r, idx) => self.var_def(*t, *s, i.clone(), &r[..], *idx),
            Enddefinitions => self.enddefinitions(),
            Timestamp(t) => self.timestamp(*t),
            ChangeScalar(i, v) => self.change_scalar(i.clone(), *v),
            ChangeVector(i, ref v) => self.change_vector(i.clone(), v),
            ChangeReal(i, v) => self.change_real(i.clone(), *v),
            ChangeString(i, ref v) => self.change_string(i.clone(), v),
            Begin(c) => self.begin(*c),
            End(_) => self.end(),
            AttributeBegin(t, ref s, ref n, a) => self.attribute_begin(*t, s, n, *a),
            AttributeEnd => self.attribute_end(),
        }
    }
}

#[test]
fn byte_vectors_validate_before_writing_and_normalize_states() {
    let mut writer = Writer::new(Vec::new());
    let id = IdCode::from(0u32);
    for invalid in [b"".as_slice(), b"012", b"0 1"] {
        assert!(writer.change_vector_bytes(id, invalid).is_err());
        assert!(writer.writer().is_empty());
    }
    writer.change_vector_bytes(id, b"01XZ").unwrap();
    writer.change_vector_bytes(id, b"xz01").unwrap();
    assert_eq!(writer.writer(), b"b01xz !\nbxz01 !\n");
}
