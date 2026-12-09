//! ThreadSanitizer model: report parsing + suppressions.
//!
//! Parses TSan console reports (`WARNING: ThreadSanitizer: data race`,
//! `heap-use-after-free`, `deadlock`, stack frames, mutex annotations)
//! and the suppressions file format (`race:`, `mutex:`, `signal:`,
//! `called_from_lib:` entries).

/// Sanitizer finding kinds TSan emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingKind {
    /// `data race`
    DataRace,
    /// `heap-use-after-free`
    HeapUseAfterFree,
    /// `stack-use-after-return`
    StackUseAfterReturn,
    /// `deadlock`
    Deadlock,
    /// `destroy of a locked mutex`
    DestroyLockedMutex,
    /// `unlock of an unlocked mutex`
    UnlockUnlockedMutex,
    /// `double lock`
    DoubleLock,
    /// Unknown/other WARNING text.
    Other,
}

impl FindingKind {
    pub fn parse(header: &str) -> Self {
        match header {
            h if h.contains("data race") => Self::DataRace,
            h if h.contains("heap-use-after-free") => Self::HeapUseAfterFree,
            h if h.contains("stack-use-after-return") => Self::StackUseAfterReturn,
            h if h.contains("deadlock") => Self::Deadlock,
            h if h.contains("destroy of a locked mutex") => Self::DestroyLockedMutex,
            h if h.contains("unlock of an unlocked mutex") => Self::UnlockUnlockedMutex,
            h if h.contains("double lock") => Self::DoubleLock,
            _ => Self::Other,
        }
    }
}

/// One stack frame in a report.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// Function symbol (demangled-ish).
    pub function: String,
    /// Source location `file:line` if present.
    pub location: Option<String>,
}

/// An access site in a race report (Read/Write of size N).
#[derive(Debug, Clone, PartialEq)]
pub struct Access {
    /// "Read" | "Write" | "Atomic"
    pub kind: String,
    pub size: Option<u64>,
    /// Thread id number.
    pub thread: Option<u32>,
    /// Thread name if shown (`T1 'name'`).
    pub thread_name: Option<String>,
    pub stack: Vec<Frame>,
    /// Previous/lock context line if present.
    pub context: Option<String>,
}

/// A parsed TSan report.
#[derive(Debug, Clone)]
pub struct Report {
    pub kind: FindingKind,
    /// SUMMARY line tail if present.
    pub summary: Option<String>,
    /// For races: previous + current accesses.
    pub accesses: Vec<Access>,
    /// Mutexes involved (from `Mutex ... locked here` lines).
    pub mutexes: Vec<MutexInfo>,
    /// Raw unmatched lines for debugging.
    pub raw_tail: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MutexInfo {
    pub address: Option<String>,
    /// Thread that locked it.
    pub thread: Option<u32>,
    pub stack: Vec<Frame>,
}

/// Parse a TSan report (one WARNING block up to blank line / SUMMARY).
pub fn parse_report(text: &str) -> Option<Report> {
    let mut lines = text.lines().peekable();
    // find WARNING header
    let mut kind = FindingKind::Other;
    let mut started = false;
    for l in lines.by_ref() {
        if l.contains("WARNING: ThreadSanitizer:") {
            kind = FindingKind::parse(l);
            started = true;
            break;
        }
    }
    if !started {
        return None;
    }
    let mut accesses: Vec<Access> = Vec::new();
    let mut mutexes: Vec<MutexInfo> = Vec::new();
    let mut summary = None;
    let mut raw_tail = Vec::new();
    // parse body
    let mut cur_access: Option<Access> = None;
    let mut cur_mutex: Option<MutexInfo> = None;
    let mut in_stack = false;
    for l in lines.by_ref() {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("SUMMARY:") {
            summary = Some(rest.trim().to_string());
            break;
        }
        if t.is_empty() {
            continue;
        }
        // access header: "  Read of size 4 at 0x... thread T1"
        if let Some(acc) = parse_access_line(t) {
            if let Some(a) = cur_access.take() {
                accesses.push(a);
            }
            if let Some(m) = cur_mutex.take() {
                mutexes.push(m);
            }
            cur_access = Some(acc);
            in_stack = true;
            continue;
        }
        // mutex locked-here header
        if t.contains("Mutex") && (t.contains("locked here") || t.contains("previously")) {
            if let Some(a) = cur_access.take() {
                accesses.push(a);
            }
            if let Some(m) = cur_mutex.take() {
                mutexes.push(m);
            }
            cur_mutex = Some(MutexInfo {
                address: None,
                thread: parse_thread(t),
                stack: Vec::new(),
            });
            in_stack = true;
            continue;
        }
        // stack frame: "    #0 0x... in func file:line"
        if t.starts_with('#') {
            if let Some(f) = parse_frame(t) {
                if let Some(a) = cur_access.as_mut() {
                    a.stack.push(f);
                } else if let Some(m) = cur_mutex.as_mut() {
                    m.stack.push(f);
                } else {
                    raw_tail.push(l.to_string());
                }
            }
            continue;
        }
        // context lines like "  'x' is located at ..."
        if let Some(acc) = cur_access.as_mut() {
            if acc.context.is_none() {
                acc.context = Some(t.to_string());
            }
        } else if let Some(m) = cur_mutex.as_mut() {
            if m.thread.is_none() {
                m.thread = parse_thread(t);
            }
        } else {
            raw_tail.push(l.to_string());
        }
        let _ = in_stack;
    }
    if let Some(a) = cur_access {
        accesses.push(a);
    }
    if let Some(m) = cur_mutex {
        mutexes.push(m);
    }
    Some(Report {
        kind,
        summary,
        accesses,
        mutexes,
        raw_tail,
    })
}

fn parse_access_line(t: &str) -> Option<Access> {
    // e.g. "Read of size 8 at 0x7f... thread T2 (or 'T2')"
    let lower = t.to_ascii_lowercase();
    let kind = if lower.contains("read of size") {
        "Read"
    } else if lower.contains("write of size") {
        "Write"
    } else if lower.starts_with("atomic") {
        "Atomic"
    } else {
        return None;
    };
    // "Read of size N at ..." — but "Previous write of size N" shifts by 1
    let toks: Vec<&str> = t.split_whitespace().collect();
    let size_pos = toks.iter().position(|w| *w == "size").map(|i| i + 1);
    let size = size_pos.and_then(|i| toks.get(i).and_then(|s| s.parse::<u64>().ok()));
    let thread = parse_thread(t);
    let thread_name = parse_thread_name(t);
    Some(Access {
        kind: kind.to_string(),
        size,
        thread,
        thread_name,
        stack: Vec::new(),
        context: None,
    })
}

fn parse_thread(t: &str) -> Option<u32> {
    // find "thread T<num>" or standalone T<num>
    let bytes = t.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'T' && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            let mut n = 0u32;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                n = n * 10 + (bytes[j] - b'0') as u32;
                j += 1;
            }
            return Some(n);
        }
        i += 1;
    }
    None
}

fn parse_thread_name(t: &str) -> Option<String> {
    // "thread T1 'worker'" → 'worker'
    if let Some(q1) = t.find('\'') {
        if let Some(q2) = t[q1 + 1..].find('\'') {
            return Some(t[q1 + 1..q1 + 1 + q2].to_string());
        }
    }
    None
}

fn parse_frame(t: &str) -> Option<Frame> {
    // "    #0 0xADDR in func_name /path/file.c:123:45" or
    // "    #0 func_name file:line"
    let t = t.trim_start_matches('#');
    let mut parts = t.splitn(2, ' ');
    let _frame_no = parts.next()?;
    let rest = parts.next()?.trim();
    // strip leading "0x... in "
    let rest = if rest.starts_with("0x") {
        // skip hex addr until " in "
        match rest.find(" in ") {
            Some(i) => rest[i + 4..].trim(),
            None => rest,
        }
    } else {
        rest
    };
    // location: last " file:line" — split on last space
    if let Some(sp) = rest.rfind(' ') {
        let (func, loc) = rest.split_at(sp);
        return Some(Frame {
            function: func.trim().to_string(),
            location: Some(loc.trim().to_string()),
        });
    }
    Some(Frame {
        function: rest.to_string(),
        location: None,
    })
}

// ---------- suppressions ----------

/// A suppression entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Suppression {
    /// race | mutex | signal | called_from_lib
    pub kind: SuppKind,
    /// Pattern matched against stack frames (substring/regex-lite).
    pub pattern: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuppKind {
    Race,
    Mutex,
    Signal,
    CalledFromLib,
    /// `ignorelist` (LSan/other sanitizers share the file sometimes).
    Ignorelist,
}

impl SuppKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "race" => Self::Race,
            "mutex" => Self::Mutex,
            "signal" => Self::Signal,
            "called_from_lib" => Self::CalledFromLib,
            "ignorelist" => Self::Ignorelist,
            _ => return None,
        })
    }
}

/// Parse a suppressions file: `kind:pattern` lines, `#` comments.
pub fn parse_suppressions(text: &str) -> Vec<Suppression> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') {
                return None;
            }
            let (kind, pat) = l.split_once(':')?;
            Some(Suppression {
                kind: SuppKind::parse(kind.trim())?,
                pattern: pat.trim().to_string(),
            })
        })
        .collect()
}

/// Does any `race:` suppression match this report's frames?
pub fn suppressed(report: &Report, supps: &[Suppression]) -> bool {
    let frames: Vec<&str> = report
        .accesses
        .iter()
        .flat_map(|a| a.stack.iter().map(|f| f.function.as_str()))
        .chain(
            report
                .mutexes
                .iter()
                .flat_map(|m| m.stack.iter().map(|f| f.function.as_str())),
        )
        .collect();
    for s in supps {
        if s.kind != SuppKind::Race {
            continue;
        }
        if frames.iter().any(|f| f.contains(&s.pattern)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const RACE_REPORT: &str = "\
==================
WARNING: ThreadSanitizer: data race (pid=1234)
  Read of size 8 at 0x7f1234 thread T1
    #0 0x5555 in reader /src/reader.c:10:5
    #1 0x6666 in main /src/main.c:20:1
  Previous write of size 8 at 0x7f1234 thread T2
    #0 0x7777 in writer /src/writer.c:30:5
    #1 0x8888 in main /src/main.c:21:1
  Location is global 'g_counter' of size 8 at 0x7f1234 (/src/main (/bin/x)+0x1000)

SUMMARY: ThreadSanitizer: data race /src/reader.c:10:5 in reader
";

    #[test]
    fn parses_data_race() {
        let r = parse_report(RACE_REPORT).unwrap();
        assert_eq!(r.kind, FindingKind::DataRace);
        assert_eq!(r.accesses.len(), 2);
        assert_eq!(r.accesses[0].kind, "Read");
        assert_eq!(r.accesses[0].size, Some(8));
        assert_eq!(r.accesses[0].thread, Some(1));
        assert_eq!(r.accesses[0].stack[0].function, "reader");
        assert_eq!(
            r.accesses[0].stack[0].location.as_deref(),
            Some("/src/reader.c:10:5")
        );
        assert_eq!(r.accesses[1].thread, Some(2));
        assert!(r.summary.unwrap().contains("data race"));
    }

    #[test]
    fn parses_kinds() {
        assert_eq!(
            FindingKind::parse("WARNING: ThreadSanitizer: heap-use-after-free"),
            FindingKind::HeapUseAfterFree
        );
        assert_eq!(
            FindingKind::parse("WARNING: ThreadSanitizer: deadlock"),
            FindingKind::Deadlock
        );
        assert_eq!(
            FindingKind::parse("WARNING: ThreadSanitizer: something else"),
            FindingKind::Other
        );
    }

    #[test]
    fn suppressions_parse_and_match() {
        let text = "# comment\nrace:reader.c\nrace:writer\nmutex:my_mutex\nsignal:SIGSEGV\n";
        let s = parse_suppressions(text);
        assert_eq!(s.len(), 4);
        let r = parse_report(RACE_REPORT).unwrap();
        assert!(suppressed(&r, &s)); // reader.c matches a frame location? frames have function names
                                     // pattern "reader" matches function name
        let s2 = parse_suppressions("race:nonexistent_fn\n");
        assert!(!suppressed(&r, &s2));
    }

    #[test]
    fn no_report_returns_none() {
        assert!(parse_report("nothing here").is_none());
    }

    #[test]
    fn thread_name_parse() {
        let a = parse_access_line("Write of size 4 at 0x1 thread T3 'worker-1'").unwrap();
        assert_eq!(a.thread, Some(3));
        assert_eq!(a.thread_name.as_deref(), Some("worker-1"));
    }
}
