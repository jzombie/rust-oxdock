use std::collections::HashMap;
use std::sync::Arc;

use oxdock_diagnostics::DiagnosticResult;

use crate::diagnostics as expand_diag;

/// Maximum bytes to buffer while scanning for the closing
/// delimiter. Closed placeholders up to this size resolve
/// normally (long banner bodies included); past it, expansion
/// fails closed with [`crate::diagnostics::placeholder_too_large`]
/// instead of flushing buffered bytes as literal template text,
/// which would leak unexpanded macros into generated files.
const MAX_PLACEHOLDER_SCAN: usize = 64 * 1024;

/// Configurable delimiter syntax for template expansion. Fixed to
/// two bytes per side by construction: the scanner indexes both
/// bytes unconditionally, so any other length would panic.
#[derive(Clone, Copy, Debug)]
pub struct TemplateDelimiters {
    pub open: [u8; 2],
    pub close: [u8; 2],
}

impl Default for TemplateDelimiters {
    fn default() -> Self {
        Self {
            open: *b"{{",
            close: *b"}}",
        }
    }
}

/// Raw placeholder resolver for the pure writer seam: receives the
/// trimmed placeholder body and returns its expansion text. Owns all
/// policy; the writer only scans delimiters and buffers bytes.
pub type RawPlaceholderResolver = Arc<dyn Fn(&str) -> DiagnosticResult<String> + Send + Sync>;

/// Streaming template expansion state machine: a pure
/// delimiter/escape scanner plus buffered writer.
///
/// Processes input bytes incrementally, resolving every placeholder
/// body through the caller-supplied [`RawPlaceholderResolver`].
/// At most `MAX_PLACEHOLDER_SCAN` bytes are held in buffer; past
/// that, scanning fails closed. Plain text streams flush
/// immediately with zero buffering. The closer search itself runs
/// through the parser's shared `PlaceholderCloseScan`, so a closer
/// inside a string arg never ends a placeholder.
pub struct StreamingExpand {
    /// Bytes accumulated as key payload inside the delimiters (no open delimiter prefix).
    buffer: Vec<u8>,
    /// Placeholder policy: classification, sourcing, and diagnostics
    /// live entirely in the caller (single owner `oxdock-core`).
    raw_resolver: RawPlaceholderResolver,
    /// State: are we currently inside a placeholder?
    in_placeholder: bool,
    /// Shared closer scan for the current placeholder: quote state
    /// and a held first closer byte persist across chunks inside
    /// it, so chunk splits cannot change where the placeholder ends.
    close_scan: oxdock_parser::template::PlaceholderCloseScan,
    /// Trailing opening byte from previous chunk : deferred across chunks.
    pending_brace: bool,
    /// Trailing backslash from previous chunk : deferred across chunks so
    /// `\{{` split across a boundary still emits a literal opener.
    pending_escape: bool,
    /// Trailing `\` + `{` from previous chunk : deferred across chunks so
    /// a `\{` split across a boundary still resolves as an escape pair.
    pending_escape_brace: bool,
    /// Configurable delimiter syntax.
    delimiters: TemplateDelimiters,
}

impl StreamingExpand {
    /// Pure-writer entry point: scan `delimiters` and resolve every
    /// placeholder body through `resolver`. Takes no sourcing or
    /// dispatch knowledge; all policy lives in the caller-supplied
    /// callback.
    pub fn writer(delimiters: TemplateDelimiters, resolver: RawPlaceholderResolver) -> Self {
        Self {
            buffer: Vec::with_capacity(256),
            raw_resolver: resolver,
            in_placeholder: false,
            close_scan: oxdock_parser::template::PlaceholderCloseScan::new(delimiters.close),
            pending_brace: false,
            pending_escape: false,
            pending_escape_brace: false,
            delimiters,
        }
    }

    /// Resolve one placeholder body through the caller-supplied
    /// raw resolver. No sourcing or dispatch lives here.
    fn resolve_key(&self, key: &str) -> DiagnosticResult<String> {
        (self.raw_resolver)(key)
    }

    /// Enter a placeholder: fresh buffer and a fresh shared closer
    /// scan, so no quote or held-closer state leaks between
    /// placeholders.
    fn enter_placeholder(&mut self) {
        self.in_placeholder = true;
        self.buffer.clear();
        self.close_scan = oxdock_parser::template::PlaceholderCloseScan::new(self.delimiters.close);
    }

    /// Process a chunk of input bytes, writing expanded output to `out`.
    /// Returns early on empty input to preserve pending boundary state.
    pub fn process_bytes(&mut self, input: &[u8], out: &mut Vec<u8>) -> DiagnosticResult<usize> {
        if input.is_empty() {
            return Ok(0);
        }

        let start_len = out.len();
        let mut i = 0;

        // A held first closer byte from the previous chunk needs no
        // preamble here: the shared close scan already holds it, and
        // the placeholder scan below feeds this chunk's first byte
        // into it, resolving or releasing the held byte as content.

        // Handle pending open brace from previous chunk
        if self.pending_brace {
            self.pending_brace = false;
            if input[0] == self.delimiters.open[1] {
                // Confirmed `{{` across boundary : enter PlaceholderScan
                self.enter_placeholder();
                i = 1; // Skip the second open byte
            } else {
                // Single open byte was just a literal : flush it
                out.push(self.delimiters.open[0]);
            }
        }

        // Handle pending escape pair from previous chunk: a trailing `\{`
        // combines with a leading `{` into a literal opener. Anything
        // else means both bytes were literal; re-emit them, then let the
        // scan below handle this chunk from the start.
        if self.pending_escape_brace {
            self.pending_escape_brace = false;
            if !input.is_empty() && input[0] == self.delimiters.open[1] {
                out.extend_from_slice(b"{{");
                i = 1;
            } else {
                out.push(b'\\');
                out.push(self.delimiters.open[0]);
            }
        }

        // Handle pending escape from previous chunk: a lone trailing `\`
        // combines with a leading `{{` into a literal opener, or with a
        // leading `\` into a literal backslash (the pair is complete, so
        // whatever follows processes normally). A lone trailing `{`
        // cannot decide yet, so it joins the deferred pair above.
        if self.pending_escape {
            self.pending_escape = false;
            if input.len() >= 2 && input[0] == b'{' && input[1] == b'{' {
                out.extend_from_slice(b"{{");
                i = 2;
            } else if input.len() == 1 && input[0] == self.delimiters.open[0] {
                self.pending_escape_brace = true;
                i = 1;
            } else if !input.is_empty() && input[0] == b'\\' {
                out.push(b'\\');
                i = 1;
            } else {
                // Not an escape : the backslash was literal; reprocess
                // this chunk from the start (a lone `{` still defers via
                // the pending_brace path below).
                out.push(b'\\');
            }
        }

        if self.in_placeholder {
            // We're inside a placeholder : scan for closing delimiter
            i = self.scan_placeholder(input, i, out)?;
        }

        // Normal state : scan for opening byte or flush literals
        while i < input.len() {
            if input[i] == b'\\' {
                if i + 2 < input.len() && input[i + 1] == b'{' && input[i + 2] == b'{' {
                    // Escaped opener : emit a literal `{{`, consume all three
                    out.extend_from_slice(b"{{");
                    i += 3;
                } else if i + 2 == input.len() && input[i + 1] == self.delimiters.open[0] {
                    // `\{` ends the chunk : defer the pair; the next
                    // chunk decides literal `{{` vs literal `\` + `{`.
                    self.pending_escape_brace = true;
                    i += 2;
                } else if i + 1 < input.len() && input[i + 1] == b'\\' {
                    // Escaped backslash : emit one `\`, consume both (this
                    // keeps `\\{{ ... }}` expanding, matching the lenient
                    // interpolator used for command arguments)
                    out.push(b'\\');
                    i += 2;
                } else if i + 1 == input.len() {
                    // Trailing backslash : defer across the chunk boundary
                    self.pending_escape = true;
                    i += 1;
                } else {
                    // Ordinary backslash : literal, reprocess what follows
                    out.push(b'\\');
                    i += 1;
                }
            } else if input[i] == self.delimiters.open[0] {
                if i + 1 < input.len() && input[i + 1] == self.delimiters.open[1] {
                    // Found open delimiter : enter PlaceholderScan
                    self.enter_placeholder();
                    i += 2;
                    i = self.scan_placeholder(input, i, out)?;
                } else if i + 1 == input.len() {
                    // Opening byte is the LAST byte of chunk : defer
                    self.pending_brace = true;
                    i += 1;
                } else {
                    // Single opening byte in the middle : flush as literal
                    out.push(self.delimiters.open[0]);
                    i += 1;
                }
            } else {
                // Flush literal bytes until we find an opening byte, a
                // backslash (potential `\{{` escape), or end of chunk
                let start = i;
                while i < input.len() && input[i] != self.delimiters.open[0] && input[i] != b'\\' {
                    i += 1;
                }
                out.extend_from_slice(&input[start..i]);
            }
        }

        Ok(out.len() - start_len)
    }

    /// Flush remaining buffer. Incomplete placeholders are treated as literals.
    pub fn flush(mut self, out: &mut Vec<u8>) -> DiagnosticResult<()> {
        // Emit held first closer byte if present: it never completed
        // the delimiter, so it is literal placeholder content. The
        // push can cross the scan cap (a MAX-sized body plus this
        // byte), which still fails closed here.
        if self.in_placeholder && self.close_scan.has_held_close() {
            self.buffer.push(self.delimiters.close[0]);
            self.check_placeholder_limit()?;
        }
        // Emit deferred opening byte if present
        if self.pending_brace {
            out.push(self.delimiters.open[0]);
            self.pending_brace = false;
        }
        // Emit deferred backslash if present
        if self.pending_escape {
            out.push(b'\\');
            self.pending_escape = false;
        }
        // Emit deferred escape pair if present
        if self.pending_escape_brace {
            out.push(b'\\');
            out.push(self.delimiters.open[0]);
            self.pending_escape_brace = false;
        }
        // If inside placeholder, emit open delimiter prefix ONCE before buffer
        if self.in_placeholder {
            out.extend_from_slice(&self.delimiters.open);
            self.in_placeholder = false;
        }
        // Flush remaining buffer as literal text
        out.extend_from_slice(&self.buffer);
        self.buffer.clear();
        Ok(())
    }

    /// Process a complete string (convenience for short command arguments).
    pub fn expand_string(self, input: &str) -> DiagnosticResult<String> {
        let mut out = Vec::with_capacity(input.len());
        let mut expander = self;
        expander.process_bytes(input.as_bytes(), &mut out)?;
        expander.flush(&mut out)?;
        Ok(String::from_utf8(out).unwrap_or_default())
    }

    /// Fail closed once the buffered placeholder body passes the
    /// scan cap. The diagnostic prefix backs up to a UTF-8
    /// boundary so a multi-byte character straddling the prefix
    /// cut never renders as replacement characters. Only buffered
    /// content counts: a closed body of exactly
    /// `MAX_PLACEHOLDER_SCAN` bytes still resolves.
    fn check_placeholder_limit(&self) -> DiagnosticResult<()> {
        if self.buffer.len() > MAX_PLACEHOLDER_SCAN {
            let mut prefix_len = self.buffer.len().min(64);
            while prefix_len < self.buffer.len()
                && prefix_len > 0
                && (self.buffer[prefix_len] & 0b1100_0000) == 0b1000_0000
            {
                prefix_len -= 1;
            }
            let prefix = String::from_utf8_lossy(&self.buffer[..prefix_len]).into_owned();
            return Err(expand_diag::placeholder_too_large(
                MAX_PLACEHOLDER_SCAN,
                &prefix,
            ));
        }
        Ok(())
    }

    /// Scan for the closing delimiter starting at position `i`,
    /// feeding every byte through the shared close scan so a
    /// closer inside a string arg cannot end the placeholder.
    /// Returns the next position to process after the placeholder.
    fn scan_placeholder(
        &mut self,
        input: &[u8],
        mut i: usize,
        out: &mut Vec<u8>,
    ) -> DiagnosticResult<usize> {
        use oxdock_parser::template::PlaceholderCloseFeed;
        while i < input.len() {
            let byte = input[i];
            i += 1;
            match self.close_scan.feed(byte) {
                PlaceholderCloseFeed::Content => {
                    self.buffer.push(byte);
                }
                PlaceholderCloseFeed::CloseFirst => {}
                PlaceholderCloseFeed::HeldCloseThenContent => {
                    self.buffer.push(self.delimiters.close[0]);
                    self.buffer.push(byte);
                }
                PlaceholderCloseFeed::HeldCloseThenCloseFirst => {
                    self.buffer.push(self.delimiters.close[0]);
                }
                PlaceholderCloseFeed::CloseComplete => {
                    // Found closing delimiter : extract key, resolve, emit expansion
                    let key = extract_key(&self.buffer);
                    let value = self.resolve_key(&key)?;
                    out.extend_from_slice(value.as_bytes());
                    self.buffer.clear();
                    self.in_placeholder = false;
                    return Ok(i);
                }
            }

            self.check_placeholder_limit()?;
        }
        Ok(i)
    }
}

/// Extract and trim key from buffer content (the bytes between delimiters).
fn extract_key(buffer: &[u8]) -> String {
    String::from_utf8_lossy(buffer).trim().to_string()
}

/// Maximum nesting for map and list literals in placeholder call
/// args: the parser's shared argument depth budget.
const MAX_LITERAL_DEPTH: usize = oxdock_parser::template::MAX_TEMPLATE_ARG_DEPTH;

/// Live-`CONST` resolver for placeholder call args: alias, name,
/// and key tail to the resolved value. Supplied by the inline path
/// (which owns the `CONST` store); the streaming path passes `None`.
pub type ConstArgResolver<'a> =
    &'a dyn Fn(&str, &str, &[String]) -> DiagnosticResult<oxdock_parser::Value>;

/// Bare-leaf error factory for placeholder call args: each expansion
/// path keeps its own key over the same walker. Returns the bare
/// `Diagnostic` (never a `Result`), so an error-only policy cannot
/// typecheck an `Ok` value through.
pub type BareArgError<'a> = &'a dyn Fn(&str) -> oxdock_diagnostics::Diagnostic;

/// Named bundle for placeholder call-arg resolution: the pre-split
/// binder sources plus the variable snapshot, an optional `CONST`
/// resolver, and the bare-leaf error factory. Threaded as one struct
/// (never positional) so sources, variables, and policies cannot
/// transpose across the inline and streaming call sites.
pub struct CallArgVecInput<'a> {
    pub arg_srcs: &'a [String],
    pub vars: &'a HashMap<String, oxdock_parser::Value>,
    /// `Some` on the inline path (live `CONST` store plus the shared
    /// descend owner); `None` on the streaming path, which keeps the
    /// historical invalid-argument error (no `CONST` store here).
    pub const_resolver: Option<ConstArgResolver<'a>>,
    /// Bare-leaf error factory: each path keeps its own key (inline
    /// `dsl.eval.*`, streaming `proc.expand.*`).
    pub on_bare: BareArgError<'a>,
}

/// Single owner for placeholder call-arg vectors: `$var.path`,
/// string, int, float, and bool literals, `{...}` and `[...]`
/// literals holding those shapes nested, plus `$ALIAS::NAME` when the
/// caller supplies a `CONST` resolver. One folder instance serves the
/// whole slice (instantiated once, never rebuilt per element), and
/// every source rides the shared parser walker, so inline strings,
/// streaming file templates, and static inference agree on
/// traversal, depth, and map/list shapes; only the leaf policies
/// differ per path.
pub fn resolve_call_arg_vec(
    input: CallArgVecInput<'_>,
) -> DiagnosticResult<Vec<oxdock_parser::Value>> {
    use oxdock_diagnostics::Diagnostic;
    use oxdock_parser::template::{CallArgFolder, ScalarLit, walk_call_arg};
    struct RuntimeCallArg<'a> {
        vars: &'a HashMap<String, oxdock_parser::Value>,
        const_resolver: Option<ConstArgResolver<'a>>,
        on_bare: BareArgError<'a>,
    }
    impl CallArgFolder for RuntimeCallArg<'_> {
        type Output = oxdock_parser::Value;
        fn depth_overflow(&self) -> Diagnostic {
            expand_diag::call_arg_too_deep(MAX_LITERAL_DEPTH)
        }
        fn empty_var(&self) -> Diagnostic {
            expand_diag::call_arg_empty_var()
        }
        fn invalid(&self, src: &str) -> Diagnostic {
            expand_diag::call_arg_invalid(src)
        }
        fn bare(&self, src: &str) -> Diagnostic {
            (self.on_bare)(src)
        }
        fn map_entry_invalid(&self, entry: &str) -> Diagnostic {
            expand_diag::map_entry_invalid(entry)
        }
        fn map_duplicate(&self, key: &str) -> Diagnostic {
            expand_diag::map_duplicate_key(key)
        }
        fn dollar(&mut self, path: Vec<String>) -> DiagnosticResult<oxdock_parser::Value> {
            resolve_value_path(&path, self.vars)
        }
        fn dollar_qualified(
            &mut self,
            src: &str,
            alias: &str,
            name: &str,
            keys: &[String],
        ) -> DiagnosticResult<oxdock_parser::Value> {
            if let Some(resolve) = self.const_resolver {
                return resolve(alias, name, keys);
            }
            Err(expand_diag::call_arg_invalid(src))
        }
        fn string(&mut self, value: String) -> oxdock_parser::Value {
            oxdock_parser::Value::string(value)
        }
        fn scalar(&mut self, lit: ScalarLit) -> oxdock_parser::Value {
            match lit {
                ScalarLit::Bool(value) => oxdock_parser::Value::bool(value),
                ScalarLit::Int(value) => oxdock_parser::Value::int(value),
                ScalarLit::Float(value) => oxdock_parser::Value::float(value),
                ScalarLit::Null => oxdock_parser::Value::null(),
            }
        }
        fn map(
            &mut self,
            entries: Vec<(String, oxdock_parser::Value)>,
        ) -> DiagnosticResult<oxdock_parser::Value> {
            Ok(oxdock_parser::Value::map(entries.into_iter().collect()))
        }
        fn list(
            &mut self,
            items: Vec<oxdock_parser::Value>,
        ) -> DiagnosticResult<oxdock_parser::Value> {
            Ok(oxdock_parser::Value::list(items))
        }
    }
    let mut folder = RuntimeCallArg {
        vars: input.vars,
        const_resolver: input.const_resolver,
        on_bare: input.on_bare,
    };
    let mut resolved = Vec::with_capacity(input.arg_srcs.len());
    for src in input.arg_srcs {
        resolved.push(walk_call_arg(src, &mut folder)?);
    }
    Ok(resolved)
}

/// Named bundle for snapshot key-path traversal: the already-resolved
/// root value plus its base name (for diagnostics) and the remaining
/// tail segments. Threaded as one struct (never positional) so root,
/// base, and keys cannot transpose at the two streaming call sites.
pub struct TraverseTemplateInput<'a> {
    pub root: &'a oxdock_parser::Value,
    pub base: &'a str,
    pub keys: &'a [String],
}

/// Single owner for streaming key-path traversal: walks the shared
/// parser `Value::traverse_key_path` and maps every shape to the
/// `proc.expand.*` key-path diagnostics. Both the placeholder
/// `{{ $var.path }}` arm (via `oxdock-core`) and the call-arg
/// `$var.path` walk (via `resolve_value_path`) ride this owner, so
/// the two can never disagree on traversal or keys. Borrows the
/// reached value from the input root (zero copy): the one caller
/// needing ownership clones at its boundary.
pub fn traverse_template_path<'a>(
    input: TraverseTemplateInput<'a>,
) -> DiagnosticResult<&'a oxdock_parser::Value> {
    use oxdock_parser::value::TraverseError;
    oxdock_parser::Value::traverse_key_path(input.root, input.keys).map_err(|err| match err {
        TraverseError::MissingKey { key } => {
            expand_diag::key_path_missing_property(input.base, &key)
        }
        TraverseError::BadIndex { segment } => {
            expand_diag::key_path_bad_index(input.base, &segment)
        }
        TraverseError::IndexOutOfBounds { index, len } => {
            expand_diag::key_path_index_out_of_bounds(input.base, index, len)
        }
        TraverseError::OnPrimitive { segment } => {
            expand_diag::key_path_on_primitive(input.base, &segment)
        }
    })
}

/// Resolve a dotted path against vars, cloning the value for the caller.
/// Call-arg guards (empty roots, nested-call shapes) stay here; the
/// walk itself runs through the shared [`traverse_template_path`]
/// owner, with errors mapped to call-arg diagnostics.
fn resolve_value_path(
    parts: &[String],
    vars: &HashMap<String, oxdock_parser::Value>,
) -> DiagnosticResult<oxdock_parser::Value> {
    if parts.is_empty() || parts[0].is_empty() {
        return Err(expand_diag::call_arg_empty_var());
    }
    let root_key = parts[0].as_str();
    let root = vars
        .get(root_key)
        .ok_or_else(|| expand_diag::undefined_script_var(root_key, None))?;
    for segment in &parts[1..] {
        if segment.contains('(') || segment.contains(')') {
            return Err(expand_diag::call_arg_nested_calls());
        }
    }
    Ok(traverse_template_path(TraverseTemplateInput {
        root,
        base: root_key,
        keys: &parts[1..],
    })?
    .clone())
}

/// Format a Value as a string for inline interpolation.
/// Render a script value as inline text: the single renderer behind
/// placeholder expansion everywhere (streaming file templates and
/// engine string expansion alike), so one value renders one way in
/// every context. Pipes are refused: they carry streams between
/// steps, not text, and silently rendering a handle hides a bug.
///
/// Float rendering is defined as `f.to_string()`: Rust's `Display` for
/// `f64` already produces the shortest round-trip decimal (Ryū since
/// 1.36), so `ECHO` / `{{ }}` output stays clean (`3.14`, not
/// `3.140000`) with no extra dependency.
pub fn format_value_for_string(val: &oxdock_parser::Value) -> DiagnosticResult<String> {
    if let Some(s) = val.as_str() {
        return Ok(s.to_string());
    }
    if let Some(i) = val.as_i64() {
        return Ok(i.to_string());
    }
    if let Some(f) = val.as_f64() {
        return Ok(f.to_string());
    }
    if let Some(b) = val.as_bool() {
        return Ok(b.to_string());
    }
    if val.is_null() {
        return Err(expand_diag::render_null());
    }
    if val.as_pipe_handle().is_some() {
        return Err(expand_diag::render_pipe());
    }
    if val.as_semaphore().is_some() {
        return Err(expand_diag::render_semaphore());
    }
    if val.as_permit().is_some() {
        return Err(expand_diag::render_permit());
    }
    if let Some(d) = val.as_duration() {
        return Ok(oxdock_parser::command::format_duration(&d));
    }
    if let Some(p) = val.as_path() {
        return Ok(p.to_string_lossy().to_string());
    }
    if let Some(items) = val.as_list() {
        let parts: Vec<String> = items
            .iter()
            .map(format_value_for_string)
            .collect::<DiagnosticResult<_>>()?;
        return Ok(parts.join(" "));
    }
    if let Some(map) = val.as_map() {
        let mut parts = Vec::with_capacity(map.len());
        for (k, v) in map.iter() {
            parts.push(format!("\"{}\": {}", k, format_value_for_string(v)?));
        }
        return Ok(parts.join(", "));
    }
    if let Some(id) = val.as_handle() {
        return Ok(format!("task#{}", id));
    }
    Ok(format!("{}", val))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Exact-match stub writer: returns the mapped value for known
    /// placeholder bodies, failing closed otherwise. No prefix or
    /// sourcing policy lives here; policy belongs to `oxdock-core`.
    fn stub_writer(pairs: &[(&str, &str)]) -> StreamingExpand {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let raw: RawPlaceholderResolver = Arc::new(move |key| {
            map.get(key)
                .cloned()
                .ok_or_else(|| expand_diag::missing_step_override(key, None))
        });
        StreamingExpand::writer(TemplateDelimiters::default(), raw)
    }

    /// Streaming-contract call-arg probe: no `CONST` store, bare
    /// leaves stay invalid. Mirrors the streaming resolver's policy
    /// so these pins execute the shared vector owner on its path.
    fn arg(
        src: &str,
        vars: &HashMap<String, oxdock_parser::Value>,
    ) -> DiagnosticResult<oxdock_parser::Value> {
        let srcs = [src.to_string()];
        let mut resolved = resolve_call_arg_vec(CallArgVecInput {
            arg_srcs: &srcs,
            vars,
            const_resolver: None,
            on_bare: &|bare| expand_diag::call_arg_invalid(bare),
        })?;
        assert_eq!(resolved.len(), 1);
        Ok(resolved.pop().expect("one source resolves to one value"))
    }

    #[test]
    fn no_placeholders() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("plain text").unwrap();
        assert_eq!(result, "plain text");
    }

    #[test]
    fn empty_input() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("").unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn unclosed_placeholder() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("{{ env:KEY").unwrap();
        assert_eq!(result, "{{ env:KEY");
    }

    #[test]
    fn unclosed_with_prefix() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("Hello {{ env:KEY").unwrap();
        assert_eq!(result, "Hello {{ env:KEY");
    }

    #[test]
    fn buffer_limit_exceeded() {
        // Past the scan cap with no closing delimiter, expansion
        // fails closed with a keyed diagnostic instead of flushing
        // the buffered bytes as literal template text.
        let expander = stub_writer(&[]);
        let mut input = b"{{ ".to_vec();
        input.extend(std::iter::repeat_n(b'x', MAX_PLACEHOLDER_SCAN + 1));
        let result = expander.expand_string(&String::from_utf8_lossy(&input));
        let err = result.expect_err("oversized placeholder must fail");
        assert_eq!(
            err.key(),
            expand_diag::placeholder_too_large(MAX_PLACEHOLDER_SCAN, "").key()
        );
    }

    #[test]
    fn closed_placeholder_at_limit_resolves() {
        // Boundary: a body of exactly MAX_PLACEHOLDER_SCAN bytes
        // plus its closer resolves; the held first closer byte is
        // delimiter, not content, so it must not trip the cap.
        let raw: RawPlaceholderResolver = Arc::new(|key| Ok(format!("R:{}", key.len())));
        let expander = StreamingExpand::writer(TemplateDelimiters::default(), raw);
        let mut input = "{{".to_string();
        input.extend(std::iter::repeat_n('x', MAX_PLACEHOLDER_SCAN));
        input.push_str("}}");
        let result = expander.expand_string(&input).unwrap();
        assert_eq!(result, format!("R:{MAX_PLACEHOLDER_SCAN}"));
    }

    #[test]
    fn unclosed_placeholder_at_limit_plus_held_byte_fails_in_flush() {
        // Boundary twin: MAX content bytes plus a lone trailing
        // closer byte at EOF become MAX + 1 buffered bytes in
        // flush, which fails closed there with the cap key.
        let expander = stub_writer(&[]);
        let mut input = "{{".to_string();
        input.extend(std::iter::repeat_n('x', MAX_PLACEHOLDER_SCAN));
        input.push('}');
        let err = expander
            .expand_string(&input)
            .expect_err("MAX body plus held byte must fail in flush");
        assert_eq!(
            err.key(),
            expand_diag::placeholder_too_large(MAX_PLACEHOLDER_SCAN, "").key()
        );
    }

    #[test]
    fn oversized_prefix_never_splits_a_codepoint() {
        // The diagnostic prefix cuts at 64 bytes; a multi-byte
        // character straddling that cut backs up to its boundary
        // instead of rendering replacement characters.
        let expander = stub_writer(&[]);
        let mut input = "{{".to_string();
        input.extend(std::iter::repeat_n('x', 63));
        input.push('é');
        input.extend(std::iter::repeat_n('x', MAX_PLACEHOLDER_SCAN));
        let err = expander
            .expand_string(&input)
            .expect_err("oversized placeholder must fail");
        assert!(
            !err.message().contains('\u{fffd}'),
            "prefix must not split a codepoint: {}",
            err.message()
        );
    }

    #[test]
    fn long_placeholder_within_limit_resolves() {
        // A closed placeholder past the old 1024-byte flush point
        // resolves normally: long banner bodies are legal input.
        let raw: RawPlaceholderResolver = Arc::new(|key| Ok(format!("R:{}", key.len())));
        let expander = StreamingExpand::writer(TemplateDelimiters::default(), raw);
        let mut input = "{{ ".to_string();
        input.extend(std::iter::repeat_n('x', 2000));
        input.push_str(" }}");
        let result = expander.expand_string(&input).unwrap();
        assert_eq!(result, "R:2000");
    }

    #[test]
    fn close_inside_string_args_does_not_end_placeholder() {
        // The resolver receives the whole call: `}}` inside double,
        // single, and triple-quoted args is arg text, and an escaped
        // quote keeps its string open across the expression.
        let raw: RawPlaceholderResolver = Arc::new(|key| Ok(format!("R:{key}")));
        for (input, key) in [
            ("{{ FOO(\"a}}b\") }}", "FOO(\"a}}b\")"),
            ("{{ FOO('a}}b') }}", "FOO('a}}b')"),
            ("{{ FOO(\"\"\"a}}b\"\"\") }}", "FOO(\"\"\"a}}b\"\"\")"),
            (r#"{{ FOO("a\"}}b") }}"#, r#"FOO("a\"}}b")"#),
            (
                "{{ COMMENT::BANNER(\"T\", \"\"\"Only (`if: ${{ inputs.x }}`) runs.\"\"\", \"#\", $d) }}",
                "COMMENT::BANNER(\"T\", \"\"\"Only (`if: ${{ inputs.x }}`) runs.\"\"\", \"#\", $d)",
            ),
        ] {
            let expander = StreamingExpand::writer(TemplateDelimiters::default(), raw.clone());
            let result = expander.expand_string(input).unwrap();
            assert_eq!(result, format!("R:{key}"), "input {input}");
        }
    }

    #[test]
    fn close_inside_strings_survives_one_byte_chunks() {
        // Every chunk-boundary alignment of quote opens, escapes,
        // triple closers, and the placeholder close agrees with the
        // whole-input scan.
        let raw: RawPlaceholderResolver = Arc::new(|key| Ok(format!("R:{key}")));
        let text = r#"{{ FOO("""${{ inputs.x }}""", "a\"}}b") }}"#;
        let mut expander = StreamingExpand::writer(TemplateDelimiters::default(), raw);
        let mut out = Vec::new();
        for chunk in text.as_bytes().chunks(1) {
            expander.process_bytes(chunk, &mut out).unwrap();
        }
        expander.flush(&mut out).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            r#"R:FOO("""${{ inputs.x }}""", "a\"}}b")"#,
        );
    }

    #[test]
    fn escaped_opener_emits_literal() {
        let expander = stub_writer(&[("env:PROJECT", "OxDock")]);
        let result = expander
            .expand_string("Built with \\{{ env:PROJECT }}")
            .unwrap();
        assert_eq!(result, "Built with {{ env:PROJECT }}");
    }

    #[test]
    fn resolved_value_passes_through() {
        let expander = stub_writer(&[("env:NAME", "World")]);
        let result = expander.expand_string("Hello {{ env:NAME }}").unwrap();
        assert_eq!(result, "Hello World");
    }

    #[test]
    fn multiple_placeholders_resolve() {
        let expander = stub_writer(&[("env:A", "X"), ("env:B", "Y")]);
        let result = expander
            .expand_string("{{ env:A }} and {{ env:B }}")
            .unwrap();
        assert_eq!(result, "X and Y");
    }

    #[test]
    fn unknown_key_propagates_resolver_error() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("{{ env:MISSING }}");
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().key(),
            "proc.expand.missing_step_override"
        );
    }

    #[test]
    fn resolver_error_inside_chunk_propagates() {
        let raw: RawPlaceholderResolver =
            Arc::new(|_| Err(expand_diag::undefined_env_var("NOPE", false)));
        let expander = StreamingExpand::writer(TemplateDelimiters::default(), raw);
        let result = expander.expand_string("a {{ x }} b");
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().key(), "proc.expand.undefined_env_var");
    }

    #[test]
    fn escaped_opener_across_chunks() {
        let mut expander = stub_writer(&[("env:PROJECT", "OxDock")]);
        let mut out = Vec::new();
        expander.process_bytes(b"Built with \\", &mut out).unwrap();
        expander
            .process_bytes(b"{{ env:PROJECT }}", &mut out)
            .unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "Built with {{ env:PROJECT }}"
        );
    }

    #[test]
    fn double_backslash_then_placeholder_expands() {
        let expander = stub_writer(&[("env:PROJECT", "OxDock")]);
        let result = expander.expand_string("\\\\{{ env:PROJECT }}").unwrap();
        assert_eq!(result, "\\OxDock");
    }

    #[test]
    fn trailing_backslash_flushes_literal() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("end\\").unwrap();
        assert_eq!(result, "end\\");
    }

    #[test]
    fn backslash_before_other_text_is_literal() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("a\\b \\{ once }").unwrap();
        assert_eq!(result, "a\\b \\{ once }");
    }

    #[test]
    fn escaped_pair_split_across_chunks() {
        let mut expander = stub_writer(&[("env:PROJECT", "OxDock")]);
        let mut out = Vec::new();
        expander.process_bytes(b"\\", &mut out).unwrap();
        expander
            .process_bytes(b"\\{{ env:PROJECT }}", &mut out)
            .unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "\\OxDock");
    }

    #[test]
    fn partial_across_chunks() {
        let mut expander = stub_writer(&[("env:NAME", "World")]);
        let mut out = Vec::new();
        expander.process_bytes(b"{{ env:NA", &mut out).unwrap();
        expander.process_bytes(b"ME }}", &mut out).unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "World");
    }

    #[test]
    fn trailing_brace_across_chunks() {
        let mut expander = stub_writer(&[("env:NAME", "World")]);
        let mut out = Vec::new();
        expander.process_bytes(b"...", &mut out).unwrap();
        expander.process_bytes(b"{", &mut out).unwrap();
        expander.process_bytes(b"{env:NAME}}", &mut out).unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "...World");
    }

    #[test]
    fn trailing_brace_at_eof() {
        let mut expander = stub_writer(&[]);
        let mut out = Vec::new();
        expander.process_bytes(b"hello{", &mut out).unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "hello{");
    }

    #[test]
    fn immediate_flush_guarantee() {
        let mut expander = stub_writer(&[]);
        let mut out = Vec::new();
        let input = std::iter::repeat_n(b'x', 1024 * 1024).collect::<Vec<_>>();
        expander.process_bytes(&input, &mut out).unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(out.len(), 1024 * 1024);
    }

    #[test]
    fn split_close_delimiter_across_chunks() {
        let mut expander = stub_writer(&[("env:NAME", "World")]);
        let mut out = Vec::new();
        expander.process_bytes(b"{{ env:NAME", &mut out).unwrap();
        expander.process_bytes(b"}}", &mut out).unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "World");
    }

    #[test]
    fn split_close_delimiter_with_trailing_content() {
        let mut expander = stub_writer(&[("env:NAME", "World")]);
        let mut out = Vec::new();
        expander.process_bytes(b"{{ env:NAME", &mut out).unwrap();
        expander.process_bytes(b"}} rest", &mut out).unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "World rest");
    }

    #[test]
    fn empty_input_preserves_pending_state() {
        let mut expander = stub_writer(&[("env:NAME", "World")]);
        let mut out = Vec::new();
        expander.process_bytes(b"{{ env:NAME", &mut out).unwrap();
        expander.process_bytes(b"", &mut out).unwrap();
        expander.process_bytes(b"}}", &mut out).unwrap();
        expander.flush(&mut out).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "World");
    }

    /// Feed input in fixed-size chunks, then flush: exercises every
    /// chunk-boundary alignment for the given split size.
    fn render_split(input: &[u8], size: usize, pairs: &[(&str, &str)]) -> String {
        let mut expander = stub_writer(pairs);
        let mut out = Vec::new();
        for chunk in input.chunks(size) {
            expander.process_bytes(chunk, &mut out).unwrap();
        }
        expander.flush(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn escaped_opener_one_byte_chunks_stays_literal() {
        let out = render_split(b"\\{{ env:NAME }}", 1, &[("env:NAME", "World")]);
        assert_eq!(out, "{{ env:NAME }}");
    }

    #[test]
    fn escaped_opener_two_byte_chunks_stays_literal() {
        let out = render_split(b"a\\{{ env:NAME }}b", 2, &[("env:NAME", "World")]);
        assert_eq!(out, "a{{ env:NAME }}b");
    }

    #[test]
    fn escaped_opener_split_variants_stay_literal() {
        for chunks in [
            vec![b"\\".as_slice(), b"{", b"{ env:NAME }}"],
            vec![b"\\{".as_slice(), b"{ env:NAME }}"],
            vec![b"\\{{ env:NAME ".as_slice(), b"}}"],
        ] {
            let mut expander = stub_writer(&[("env:NAME", "World")]);
            let mut out = Vec::new();
            for chunk in chunks {
                expander.process_bytes(chunk, &mut out).unwrap();
            }
            expander.flush(&mut out).unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out),
                "{{ env:NAME }}",
                "chunks must not corrupt the escape"
            );
        }
    }

    #[test]
    fn plain_opener_split_chunks_still_expands() {
        let out = render_split(b"{{ env:NAME }}", 1, &[("env:NAME", "World")]);
        assert_eq!(out, "World");
    }

    #[test]
    fn double_backslash_split_chunks_still_expands() {
        let out = render_split(b"\\\\{{ env:NAME }}", 1, &[("env:NAME", "World")]);
        assert_eq!(out, "\\World");
    }

    #[test]
    fn trailing_escape_brace_flushes_literal() {
        let expander = stub_writer(&[]);
        let result = expander.expand_string("end\\{").unwrap();
        assert_eq!(result, "end\\{");
    }

    #[test]
    fn substituted_value_is_not_rescanned() {
        // Substituted values are terminal text, never re-expanded:
        // the writer resolves one level only.
        let raw: RawPlaceholderResolver = Arc::new(|_| Ok("{{ env:OTHER }}".to_string()));
        let expander = StreamingExpand::writer(TemplateDelimiters::default(), raw);
        let result = expander.expand_string("Hello {{ NAME }}").unwrap();
        assert_eq!(result, "Hello {{ env:OTHER }}");
    }

    #[test]
    fn call_output_stays_literal() {
        // A resolver returning `{{ }}` text stays literal, mirroring
        // the old call-output pin without call policy in this crate.
        let raw: RawPlaceholderResolver = Arc::new(|_| Ok("x {{ env:NOPE }} y".to_string()));
        let expander = StreamingExpand::writer(TemplateDelimiters::default(), raw);
        let result = expander.expand_string("{{ T::SHOUT($any) }}").unwrap();
        assert_eq!(result, "x {{ env:NOPE }} y");
    }

    #[test]
    fn nested_braces() {
        // Single interior braces must not open or close a
        // delimiter: the scanner only treats the two-byte sides
        // as structure.
        let expander = stub_writer(&[("env:KEY{1}", "val")]);
        let result = expander.expand_string("{{ env:KEY{1} }}").unwrap();
        assert_eq!(result, "val");
    }

    #[test]
    fn file_template_control_escapes_stay_literal() {
        // File templates only unescape delimiters (`\\`, `\{{`):
        // DSL string-literal control escapes stay byte-identical so
        // JSON, shell, and regex content survives. Intentionally
        // distinct from `oxdock-parser::template` DSL unescaping.
        let expander = stub_writer(&[]);
        let result = expander.expand_string("a\\nb\\tc\\rd\\\"e").unwrap();
        assert_eq!(result, "a\\nb\\tc\\rd\\\"e");
        let expander = stub_writer(&[("env:P", "OxDock")]);
        let result = expander.expand_string("Built with \\{{ env:P }}").unwrap();
        assert_eq!(result, "Built with {{ env:P }}");
    }

    #[test]
    fn raw_writer_resolves_through_callback_only() {
        let raw: RawPlaceholderResolver = Arc::new(|key| Ok(format!("R:{key}")));
        let out = StreamingExpand::writer(TemplateDelimiters::default(), raw)
            .expand_string("a {{ env:FOO }} b")
            .unwrap();
        assert_eq!(out, "a R:env:FOO b");
    }

    #[test]
    fn raw_writer_honors_custom_delimiters() {
        let raw: RawPlaceholderResolver = Arc::new(|key| Ok(format!("R:{key}")));
        let delimiters = TemplateDelimiters {
            open: *b"[[",
            close: *b"]]",
        };
        let out = StreamingExpand::writer(delimiters, raw)
            .expand_string("a [[x]] b {{y}}")
            .unwrap();
        assert_eq!(out, "a R:x b {{y}}");
    }

    #[test]
    fn placeholder_arg_literal_shapes() {
        // Empty map, number, bool, and float literals resolve
        // without variables.
        let vars = HashMap::new();
        let empty = arg("{}", &vars).unwrap();
        assert_eq!(empty.type_name(), "MAP");
        let num = arg("42", &vars).unwrap();
        assert_eq!(num.as_i64(), Some(42));
        let flag = arg("true", &vars).unwrap();
        assert_eq!(flag.as_bool(), Some(true));
        let float = arg("3.5", &vars).unwrap();
        assert_eq!(float.as_f64(), Some(3.5));
        let text = arg("\"hi\"", &vars).unwrap();
        assert_eq!(text.as_str(), Some("hi"));
    }

    #[test]
    fn placeholder_arg_map_and_list_shapes() {
        // Map plus list literals resolve to typed collections via
        // the shared template grammar.
        let vars = HashMap::new();
        let map = arg("{a: 1, b: \"x\"}", &vars).unwrap();
        let entries = map.as_map().expect("map");
        assert_eq!(entries.get("a").and_then(|v| v.as_i64()), Some(1));
        assert_eq!(entries.get("b").and_then(|v| v.as_str()), Some("x"));
        let list = arg("[1, true]", &vars).unwrap();
        let items = list.as_list().expect("list");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].as_i64(), Some(1));
        assert_eq!(items[1].as_bool(), Some(true));
    }

    #[test]
    fn placeholder_arg_commas_nest_inside_quotes() {
        // Commas inside quoted map values never split entries.
        let vars = HashMap::new();
        let map = arg("{min_level: 2, format: \"a,b\"}", &vars).unwrap();
        let entries = map.as_map().expect("map");
        assert_eq!(entries.get("format").and_then(|v| v.as_str()), Some("a,b"));
        assert_eq!(entries.get("min_level").and_then(|v| v.as_i64()), Some(2));
    }

    #[test]
    fn placeholder_arg_var_refs_nest_in_collections() {
        // `$var` references resolve inside nested maps and lists.
        let mut vars = HashMap::new();
        vars.insert("depth".into(), oxdock_parser::Value::int(2));
        let map = arg("{n: $depth, tags: [\"a\", \"b\"]}", &vars).unwrap();
        let entries = map.as_map().expect("map");
        assert_eq!(entries.get("n").and_then(|v| v.as_i64()), Some(2));
        let tags = entries.get("tags").and_then(|v| v.as_list()).expect("list");
        assert_eq!(tags.len(), 2);
        let missing = arg("$nope", &vars);
        assert!(missing.is_err());
    }

    #[test]
    fn placeholder_arg_rejects_malformed_literals() {
        let vars = HashMap::new();
        for bad in ["{a}", "{a: 1, a: 2}", "{\"a\": 1: 2}", "[1", "{a: 1"] {
            assert!(arg(bad, &vars).is_err(), "must fail: {bad}");
        }
    }

    #[test]
    fn placeholder_arg_rejects_adjacent_strings() {
        // Missing commas and infix expressions never merge.
        let vars = HashMap::new();
        for bad in ["\"a\" \"b\"", "\"a\" + \"b\"", "\"foo\\\""] {
            assert!(arg(bad, &vars).is_err(), "must fail: {bad}");
        }
        // Multi-arg splitting also rejects adjacent literals.
        let args = oxdock_parser::template::split_placeholder_args("\"a\" \"b\"");
        assert_eq!(args.len(), 1);
        assert!(arg(&args[0], &vars).is_err());
    }

    #[test]
    fn placeholder_arg_brackets_inside_block_strings() {
        // Brackets inside triple-quoted block strings stay literal.
        let vars = HashMap::new();
        let list = arg("[\"\"\"a]b\"\"\"]", &vars).unwrap();
        let items = list.as_list().expect("list");
        assert_eq!(items[0].as_str(), Some("a]b"));
        let map = arg("{k: \"\"\"a}b\"\"\"}", &vars).unwrap();
        let entries = map.as_map().expect("map");
        assert_eq!(entries.get("k").and_then(|v| v.as_str()), Some("a}b"));
    }

    #[test]
    fn placeholder_arg_quotes_match() {
        // Single quotes resolve exactly like double quotes.
        let vars = HashMap::new();
        for (double, single) in [
            ("\"hi\"", "'hi'"),
            ("\"a,b\"", "'a,b'"),
            ("{k: \"v\"}", "{k: 'v'}"),
            ("{\"k\": \"v\"}", "{'k': 'v'}"),
            ("[\"a\"]", "['a']"),
        ] {
            let left = arg(double, &vars).unwrap();
            let right = arg(single, &vars).unwrap();
            assert_eq!(
                format_value_for_string(&left).unwrap(),
                format_value_for_string(&right).unwrap(),
                "quote style must not matter: {double} vs {single}"
            );
        }
    }

    #[test]
    fn placeholder_arg_block_string_matches_line_string() {
        let vars = HashMap::new();
        let plain = arg("\"Release installs\"", &vars).unwrap();
        let block = arg("\"\"\"Release installs\"\"\"", &vars).unwrap();
        assert_eq!(plain.as_str(), block.as_str());
    }

    #[test]
    fn placeholder_arg_nested_comma_split() {
        // Nested commas split only at the top level.
        let args = oxdock_parser::template::split_placeholder_args("{a: 1, b: \"x\"}, [1, true]");
        assert_eq!(args.len(), 2);
        let vars = HashMap::new();
        let first = arg(&args[0], &vars).unwrap();
        assert_eq!(first.type_name(), "MAP");
        let second = arg(&args[1], &vars).unwrap();
        assert_eq!(second.type_name(), "LIST");
    }

    #[test]
    fn placeholder_arg_nested_map_duplicate_keeps_proc_key() {
        // Nested `{...}` values recurse through the shared parser
        // walker (not a local twin), while the duplicate-key error
        // keeps the streaming `proc.expand` key: static inference
        // reports its own `dsl.check` key for the same shape.
        let vars = HashMap::new();
        let err = arg("{k: {a: 1, a: 2}}", &vars).expect_err("nested dup must fail");
        assert_eq!(err.key(), "proc.expand.map_duplicate_key");
    }

    #[test]
    fn call_arg_vec_resolves_each_source_in_order() {
        // The vector owner resolves every pre-split source through
        // the shared walker in order, so inline and streaming call
        // sites agree on arity and per-element errors by
        // construction. A bare leaf reaches the caller-supplied
        // policy (distinct test-only key proving `on_bare`
        // dispatch, not the shared invalid fallback).
        let mut vars = HashMap::new();
        vars.insert("a".to_string(), oxdock_parser::Value::int(1));
        let srcs = vec![
            "$a".to_string(),
            "[1, true]".to_string(),
            "{k: 1}".to_string(),
        ];
        let resolved = resolve_call_arg_vec(CallArgVecInput {
            arg_srcs: &srcs,
            vars: &vars,
            const_resolver: None,
            on_bare: &|bare| expand_diag::call_arg_invalid(bare),
        })
        .expect("all three sources must resolve");
        assert_eq!(resolved.len(), 3);
        assert_eq!(resolved[0], oxdock_parser::Value::int(1));
        assert_eq!(
            resolved[1],
            oxdock_parser::Value::list(vec![
                oxdock_parser::Value::int(1),
                oxdock_parser::Value::bool(true),
            ])
        );
        assert_eq!(
            resolved[2],
            oxdock_parser::Value::map(
                [("k".to_string(), oxdock_parser::Value::int(1))]
                    .into_iter()
                    .collect()
            )
        );
        // Element 0 is a quoted string literal (succeeds), so the
        // failure below proves element 1 reached `on_bare`: the
        // test-only key plus the failing source in the message
        // distinguish policy dispatch from the shared invalid
        // fallback and from an element-0 failure.
        let err = resolve_call_arg_vec(CallArgVecInput {
            arg_srcs: &["\"ok\"".to_string(), "bare_nope".to_string()],
            vars: &vars,
            const_resolver: None,
            on_bare: &|bare| {
                oxdock_diagnostics::Diagnostic::new(
                    "test.on_bare",
                    format!("bare:{bare}"),
                    std::collections::BTreeMap::new(),
                )
            },
        })
        .expect_err("bare second element must fail with the policy key");
        assert_eq!(err.key(), "test.on_bare");
        assert_eq!(err.message(), "bare:bare_nope");
    }
}
