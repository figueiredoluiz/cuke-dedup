use super::*;

/// Simulates one pipe read failure followed by EOF.
struct Fault(Option<io::ErrorKind>);

impl Read for Fault {
    /// Returns the configured error once, then signals end of input.
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        match self.0.take() {
            Some(kind) => Err(kind.into()),
            None => Ok(0),
        }
    }
}

/// Only interrupted reads may resume, even after some output was retained.
#[test]
fn diagnostic_reads_retry_interruptions_and_propagate_failures() {
    for kind in [io::ErrorKind::Interrupted, io::ErrorKind::BrokenPipe] {
        let input = b"be"
            .as_slice()
            .chain(Fault(Some(kind)))
            .chain(&b"fore"[..]);
        let result = read_git_diagnostics(input, &AtomicBool::new(false));
        if kind == io::ErrorKind::Interrupted {
            let output = result.unwrap();
            assert_eq!(output.prefix, b"before");
            assert!(!output.truncated);
        } else {
            assert_eq!(result.err().expect("partial success").kind(), kind);
        }
    }
    let input = Fault(Some(io::ErrorKind::BrokenPipe));
    let cancelled = read_git_diagnostics(input, &AtomicBool::new(true)).unwrap();
    assert!(cancelled.prefix.is_empty());
    assert!(!cancelled.truncated);
}

/// A worker panic must fail the operation without returning its payload as Git output.
#[test]
fn diagnostic_join_distinguishes_success_from_a_worker_panic() {
    std::thread::scope(|scope| {
        let success = scope.spawn(|| b"note");
        assert_eq!(join_diagnostics(success).unwrap(), b"note");
        let failure = scope.spawn(|| panic!("private worker detail"));
        let error = join_diagnostics(failure).unwrap_err();
        assert_eq!(error.to_string(), "Git diagnostic reader failed");
    });
}
