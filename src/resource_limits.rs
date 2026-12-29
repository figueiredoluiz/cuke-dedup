//! Resource limits for repository inputs, retained evidence and outputs.

use anyhow::{Context, Result};
use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) const MAX_PROJECT_INPUT_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MAX_CONCRETE_FEATURE_STEPS: usize = 250_000;
pub(crate) const MAX_FEATURE_STEP_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_FEATURE_STEP_SCAN_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_CONFIG_INPUT_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_SUPPRESSION_REASON_CHARS: usize = 512;
pub(crate) const MAX_BASELINE_INPUT_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MAX_UNUSED_FINDINGS: usize = 10_000;
pub(crate) const MAX_ORACLE_RECORDS: usize = 100_000;
pub(crate) const MAX_ORACLE_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_DIAGNOSTIC_RECORDS: usize = 4_096;
pub(crate) const MAX_DIAGNOSTIC_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_REGEX_PATTERN_BYTES: usize = 1024 * 1024;
pub(crate) const REGEX_SIZE_LIMIT_BYTES: usize = 1024 * 1024;
pub(crate) const REGEX_DFA_SIZE_LIMIT_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_STATIC_OVERLAP_FINDINGS: usize = 10_000;
pub(crate) const MAX_AMBIGUITY_MEMBERSHIPS: usize = 1_000_000;
pub(crate) const MAX_AMBIGUITY_GROUPS: usize = 25_000;
pub(crate) const MAX_AMBIGUITY_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
/// Weighted input bytes per direct, indirect or compiled witness matching pass.
pub(crate) const MAX_MATCH_SCAN_BYTES: usize = 256 * 1024 * 1024;
pub(crate) const MAX_DIRECT_MATCH_SCANS: usize = 64_000_000;
pub(crate) const MAX_DIRECT_MATCHES: usize = 64_000_000;
pub(crate) const MAX_DIRECT_MATCH_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_REGISTRATION_MODULES: usize = 1_024;
pub(crate) const MAX_REGISTRATION_MODULE_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_ASSERTION_RESOLUTION_WORK: usize = 1_000_000;
pub(crate) const MAX_ECMASCRIPT_HANDLER_WORK_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_REGISTRATION_RESOLUTION_STATES: usize = 16_384;
pub(crate) const MAX_PROJECT_CONFIG_EXTENDS_DEPTH: usize = 16;
pub(crate) const MAX_PROJECT_METADATA_FILES: usize = 1_024;
pub(crate) const MAX_PROJECT_METADATA_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_PROJECT_MODULE_MAPPINGS: usize = 16_384;
pub(crate) const MAX_MEMOIZED_RESOLUTION_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_WORKSPACE_SCAN_ENTRIES: usize = 100_000;
pub(crate) const MAX_DEPENDENCY_CANDIDATE_PROBES: usize = 1_000_000;
pub(crate) const MAX_CHANGED_PATH_RECORDS: usize = 100_000;
pub(crate) const MAX_CHANGED_PATH_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_DISCOVERY_WALK_ENTRIES: usize = 1_000_000;
pub(crate) const MAX_DISCOVERY_SELECTED_FILES: usize = 100_000;
pub(crate) const MAX_DISCOVERY_SOURCE_BYTES: usize = 512 * 1024 * 1024;
pub(crate) const MAX_DISCOVERY_GLOB_EVALUATIONS: usize = 64_000_000;
pub(crate) const MAX_GHERKIN_MARKDOWN_CANDIDATES: usize = 10_000;
pub(crate) const MAX_GHERKIN_MARKDOWN_PROBE_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_GHERKIN_MARKDOWN_PROBES: usize = 128;
pub(crate) const GHERKIN_MARKDOWN_RESTORE_BATCH_SIZE: usize = 32;
pub(crate) const MAX_CANDIDATE_COMPARISONS: usize = 2_000_000;
pub(crate) const MAX_STRUCTURAL_CLASS_COMPARISONS: usize = 250_000;
pub(crate) const SOURCE_CLASSIFICATION_PREFIX_BYTES: usize = 64 * 1024;
pub(crate) const MINIFIED_MEAN_LINE_BYTES: usize = 200;

/// Maximum retained bytes for one buffered-report text field, including its omission marker.
pub(crate) const MAX_REPORT_FIELD_BYTES: usize = 8 * 1024;
/// Includes escaping, repeated HTML evidence, and report structure.
pub(crate) const MAX_BUFFERED_REPORT_BYTES: usize = 16 * 1024 * 1024;

/// Why the guarded Cucumber expression parser declined a matcher.
pub(crate) enum CucumberExpressionParseError {
    InvalidNesting,
    Unsupported,
    ResourceLimit,
}

/// Caps work from alternative lookahead independently of a matcher's byte length.
const MAX_CUCUMBER_EXPRESSION_WORK: usize = 4 * 1024 * 1024;

/// Checks nesting and admits parser work before entering the dependency.
pub(crate) fn parse_cucumber_expression(
    matcher: &str,
    admit: impl FnOnce(usize) -> bool,
) -> Result<
    cucumber_expressions::ast::Expression<cucumber_expressions::ast::Spanned<'_>>,
    CucumberExpressionParseError,
> {
    let work =
        cucumber_expression_parse_work(matcher).ok_or_else(|| cucumber_nesting_error(matcher))?;
    if !admit(work) || work > MAX_CUCUMBER_EXPRESSION_WORK {
        return Err(CucumberExpressionParseError::ResourceLimit);
    }
    cucumber_expressions::Expression::parse(matcher)
        .map_err(|_| CucumberExpressionParseError::Unsupported)
}

/// Estimates repeated alternative lookahead per word and rejects nested parts.
fn cucumber_expression_parse_work(matcher: &str) -> Option<usize> {
    let mut closing = None;
    let mut alternation = false;
    let mut word_start = 0;
    let mut total = 0usize;
    let mut bytes = matcher.bytes().enumerate();
    while let Some((index, byte)) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next();
            }
            b'(' | b'{' if closing.is_some() => return None,
            b'(' => {
                closing = Some(b')');
            }
            b'{' => {
                total = total.saturating_add(cucumber_word_work(
                    &matcher.as_bytes()[word_start..index],
                    alternation,
                ));
                word_start = index;
                alternation = false;
                closing = Some(b'}');
            }
            b'}' if closing == Some(byte) => {
                total = total.saturating_add(index + 1 - word_start);
                word_start = index + 1;
                closing = None;
            }
            b'/' if closing.is_none() => alternation = true,
            b' ' if closing.is_none() => {
                total = total.saturating_add(
                    cucumber_word_work(&matcher.as_bytes()[word_start..index], alternation)
                        .saturating_add(1),
                );
                word_start = index + 1;
                alternation = false;
            }
            _ if closing == Some(byte) => closing = None,
            _ => {} // pattern-ok: ordinary bytes neither open nor close a part or end a word.
        }
    }
    Some(total.saturating_add(cucumber_word_work(
        &matcher.as_bytes()[word_start..],
        alternation,
    )))
}

/// Distinguishes nested groups from dangling optional markers handled as literal fallback text.
fn cucumber_nesting_error(matcher: &str) -> CucumberExpressionParseError {
    let mut optional_depth = 0;
    let mut contains_part = false;
    let mut parameter = false;
    let mut bytes = matcher.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next();
            }
            b'(' | b'{' if parameter => return CucumberExpressionParseError::InvalidNesting,
            b'}' => parameter = false,
            b'{' => {
                parameter = true;
                contains_part = optional_depth > 0;
            }
            b'(' => {
                optional_depth += 1usize;
                contains_part = false;
            }
            b')' if !parameter && optional_depth > 0 => {
                if contains_part {
                    return CucumberExpressionParseError::InvalidNesting;
                }
                optional_depth -= 1;
                contains_part = optional_depth > 0;
            }
            _ => {} // pattern-ok: literal text does not introduce a nested part.
        }
    }
    CucumberExpressionParseError::Unsupported
}

/// Sums the unread suffix at each retry, or one full pass for a slash-separated alternation.
fn cucumber_word_work(word: &[u8], alternation: bool) -> usize {
    if alternation {
        return word.len();
    }
    let mut work = 0usize;
    let mut in_optional = false;
    let mut in_text = false;
    let mut bytes = word.iter().copied().enumerate();
    while let Some((start, byte)) = bytes.next() {
        if in_optional {
            if byte == b')' {
                in_optional = false;
            }
        } else {
            in_optional = byte == b'(';
            if in_optional || !in_text {
                work = work.saturating_add(word.len() - start);
            }
            in_text = !in_optional;
        }
        if byte == b'\\' {
            bytes.next();
        }
    }
    work
}

/// Borrows short text; samples long text on a UTF-8 boundary before allocating or sanitizing it.
/// The marker counts omitted source bytes, including bytes removed to make room for the marker.
/// The fixed internal limit must leave at least 64 bytes for that marker.
pub(crate) fn sample_text(value: &str, limit: usize) -> std::borrow::Cow<'_, str> {
    match omission_cut(value.as_bytes(), value.len(), limit) {
        None => std::borrow::Cow::Borrowed(value),
        Some((end, marker)) => std::borrow::Cow::Owned(format!("{}{marker}", &value[..end])),
    }
}

/// Cut point and omission marker for a value `original_len` bytes long whose first bytes are
/// `prefix`; `None` when it fits. Works on bytes so callers can bound the copy of oversized or
/// non-UTF-8 input. The cut never splits a UTF-8 sequence that starts before it.
pub(crate) fn omission_cut(
    prefix: &[u8],
    original_len: usize,
    limit: usize,
) -> Option<(usize, String)> {
    assert!(
        limit >= 64,
        "text limit must accommodate the omission marker"
    );
    if original_len <= limit {
        return None;
    }
    let mut end = (limit - 64).min(prefix.len());
    // The nearest non-continuation byte within three bytes: when it starts a valid character that
    // crosses the cut, the cut moves to it. ASCII and invalid bytes never move it.
    let start = (end.saturating_sub(3)..end)
        .rev()
        .find(|&index| prefix[index] & 0xC0 != 0x80);
    if let Some(lead) = start {
        let window = &prefix[lead..prefix.len().min(lead + 4)];
        let width = window
            .utf8_chunks()
            .next()
            .and_then(|chunk| chunk.valid().chars().next())
            .map_or(1, char::len_utf8);
        if lead + width > end {
            end = lead;
        }
    }
    Some((end, format!("… [{} bytes omitted]", original_len - end)))
}

/// Rejects a write before it would exceed the byte ceiling, including serialization escapes.
pub(crate) struct LimitedWriter<W> {
    pub(crate) inner: W,
    pub(crate) remaining: usize,
}

impl<W: std::io::Write> std::io::Write for LimitedWriter<W> {
    /// Forwards a fitting write and charges only bytes actually accepted by the inner writer.
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(std::io::Error::other("output byte limit exceeded"));
        }
        let written = self.inner.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    /// Flushes the wrapped writer, preserving its error.
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Work counted against a limit. `charge` always takes the work and reports a total past the limit;
/// `admit` takes it only when the total stays within the limit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkBudget {
    limit: usize,
    spent: usize,
}

impl WorkBudget {
    /// A budget of `limit` with nothing spent.
    pub(crate) const fn new(limit: usize) -> Self {
        Self { limit, spent: 0 }
    }

    /// Charges `amount`, saturating, and reports whether the total now exceeds the limit. The total
    /// never decreases, so once it exceeds the limit every later charge reports it too.
    pub(crate) fn charge(&mut self, amount: usize) -> bool {
        self.spent = self.spent.saturating_add(amount);
        self.spent > self.limit
    }

    /// Charges `amount` only when the total stays within the limit, and reports whether it did.
    /// A refusal does not latch: a smaller later amount may still fit, so a caller that must not
    /// admit anything after a cut stops at the first refusal or records it itself.
    pub(crate) fn admit(&mut self, amount: usize) -> bool {
        let fits = self.fits(amount);
        if fits {
            self.spent = self.spent.saturating_add(amount);
        }
        fits
    }

    /// Reports whether `amount` would keep the total within the limit, charging nothing. A caller
    /// that charges only after later work succeeds checks here first.
    pub(crate) const fn fits(&self, amount: usize) -> bool {
        self.spent.saturating_add(amount) <= self.limit
    }

    /// The limit this budget was created with.
    pub(crate) const fn limit(&self) -> usize {
        self.limit
    }

    /// The allowance available to a new operation.
    pub(crate) const fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.spent)
    }

    /// The total charged so far.
    #[cfg(test)]
    pub(crate) const fn spent(&self) -> usize {
        self.spent
    }
}

/// Charges an attempted filesystem lookup, including a miss, before touching the filesystem.
pub(crate) fn charge_dependency_probe(budget: &mut WorkBudget) -> Result<()> {
    anyhow::ensure!(
        budget.admit(1),
        "dependency resolution exceeds the {}-candidate probe limit",
        budget.limit()
    );
    Ok(())
}

/// Tests a dependency path for a regular file only when there is enough work allowance.
pub(crate) fn dependency_file_exists(path: &Path, budget: &mut WorkBudget) -> Result<bool> {
    charge_dependency_probe(budget)?;
    Ok(path.is_file())
}

/// Work counted against one limit across a whole run and within the current pass. Exhaustion
/// latches: once either total exceeds the limit every later check reports it, including after a
/// new pass restarts the per-pass total.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PassBudget {
    limit: usize,
    run: usize,
    pass: usize,
    exhausted: bool,
}

impl PassBudget {
    /// A budget of `limit` for the run and for each pass, not yet exhausted.
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            limit,
            run: 0,
            pass: 0,
            exhausted: false,
        }
    }

    /// Charges work that spans every pass and reports latched exhaustion.
    pub(crate) fn charge_run(&mut self, amount: usize) -> bool {
        self.run = self.run.saturating_add(amount);
        self.latch()
    }

    /// Charges work to the current pass and reports latched exhaustion.
    pub(crate) fn charge_pass(&mut self, amount: usize) -> bool {
        self.pass = self.pass.saturating_add(amount);
        self.latch()
    }

    /// Restarts the per-pass total, keeping run work and the latch, and reports exhaustion.
    pub(crate) fn begin_pass(&mut self) -> bool {
        self.pass = 0;
        self.latch()
    }

    /// Reports latched exhaustion.
    pub(crate) const fn exhausted(&self) -> bool {
        self.exhausted
    }

    /// Latches either total exceeding the limit and reports the latched state.
    fn latch(&mut self) -> bool {
        self.exhausted |= self.run > self.limit || self.pass > self.limit;
        self.exhausted
    }

    /// Replaces the limit, keeping the work already charged, and latches a total now over it.
    #[cfg(test)]
    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.latch();
    }

    /// Work charged across the run and within the current pass.
    #[cfg(test)]
    pub(crate) const fn spent(&self) -> (usize, usize) {
        (self.run, self.pass)
    }
}

/// An input that exceeded the read ceiling, with the extent already observed.
#[derive(Debug)]
pub(crate) struct InputLimitExceeded {
    path: PathBuf,
    kind: &'static str,
    limit: u64,
    observed: u64,
}

impl InputLimitExceeded {
    /// Preserves a second limit when the reader already proved that input exceeded it.
    pub(crate) fn for_limit(self, limit: u64) -> Option<Self> {
        (self.observed > limit).then_some(Self { limit, ..self })
    }
}

impl fmt::Display for InputLimitExceeded {
    /// Writes the kind, path and byte limit with a hint to shrink the file.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} {} exceeds the {}-byte input limit; reduce the file before retrying",
            self.kind,
            self.path.display(),
            self.limit
        )
    }
}

impl Error for InputLimitExceeded {}

/// Reads `path` as UTF-8, failing with `InputLimitExceeded` when metadata or the bytes read exceed
/// `limit`; open, metadata and read failures and invalid UTF-8 return other contextual errors.
pub(crate) fn read_utf8(path: &Path, kind: &'static str, limit: u64) -> Result<String> {
    let file =
        File::open(path).with_context(|| format!("failed to read {kind} {}", path.display()))?;
    read_file_utf8(file, path, kind, limit)
}

/// Reads at most `limit` bytes of `path`, failing with `InputLimitExceeded` past it.
pub(crate) fn read_bytes(path: &Path, kind: &'static str, limit: u64) -> Result<Vec<u8>> {
    let file =
        File::open(path).with_context(|| format!("failed to read {kind} {}", path.display()))?;
    read_file_bytes(file, path, kind, limit)
}

/// Reads bounded UTF-8 from an already opened file, including files bound to a verified directory.
pub(crate) fn read_file_utf8(
    file: File,
    path: &Path,
    kind: &'static str,
    limit: u64,
) -> Result<String> {
    String::from_utf8(read_file_bytes(file, path, kind, limit)?)
        .with_context(|| format!("{kind} {} is not valid UTF-8", path.display()))
}

/// Reads at most `limit` bytes from an already opened file, failing with `InputLimitExceeded` past it.
pub(crate) fn read_file_bytes(
    file: File,
    path: &Path,
    kind: &'static str,
    limit: u64,
) -> Result<Vec<u8>> {
    let metadata = file
        .metadata()
        .with_context(|| format!("failed to inspect {kind} {}", path.display()))?;
    if metadata.len() > limit {
        return Err(InputLimitExceeded {
            path: path.to_owned(),
            kind,
            limit,
            observed: metadata.len(),
        }
        .into());
    }

    // The metadata check rejects known-large regular files without allocating for them. The
    // bounded reader also handles files that grow between metadata and read, and special files
    // whose metadata does not expose their eventual length.
    let mut bytes = Vec::with_capacity(metadata.len().min(limit) as usize);
    (&file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read {kind} {}", path.display()))?;
    if bytes.len() as u64 > limit {
        let read = bytes.len() as u64;
        let observed = file
            .metadata()
            .map_or(read, |metadata| read.max(metadata.len()));
        return Err(InputLimitExceeded {
            path: path.to_owned(),
            kind,
            limit,
            observed,
        }
        .into());
    }
    Ok(bytes)
}

/// Reports whether any cause in `error`'s chain is an `InputLimitExceeded` or a containment
/// refusal: both fail loading instead of becoming a warning or a fallback.
pub(crate) fn is_fatal_input_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<InputLimitExceeded>().is_some()
            || cause
                .downcast_ref::<crate::contained_read::ContainmentRefused>()
                .is_some()
    })
}

/// Returns the standard input-limit diagnostic when metadata already proves a file is too large.
/// Metadata failures and files that can still grow are left to the bounded reader.
pub(crate) fn known_input_limit_exceeded(
    path: &Path,
    kind: &'static str,
    limit: u64,
) -> Option<String> {
    let observed = std::fs::metadata(path).ok()?.len();
    (observed > limit).then(|| {
        InputLimitExceeded {
            path: path.to_owned(),
            kind,
            limit,
            observed,
        }
        .to_string()
    })
}

/// Compiles `pattern` with the release program and lazy-DFA size limits.
pub(crate) fn compile_regex(pattern: &str) -> Result<regex::Regex, regex::Error> {
    compile_regex_with_limits(pattern, REGEX_SIZE_LIMIT_BYTES, REGEX_DFA_SIZE_LIMIT_BYTES)
}

/// Compiles `pattern` with the given program size limit and lazy-DFA cache limit.
pub(crate) fn compile_regex_with_limits(
    pattern: &str,
    size_limit: usize,
    dfa_size_limit: usize,
) -> Result<regex::Regex, regex::Error> {
    regex::RegexBuilder::new(pattern)
        .size_limit(size_limit)
        .dfa_size_limit(dfa_size_limit)
        .build()
}

#[cfg(test)]
mod tests;
