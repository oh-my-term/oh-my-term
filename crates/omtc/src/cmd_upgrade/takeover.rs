use super::*;

/// What is kept of a child's pipe (issue #16, codex round 8, P1): the
/// FIRST bytes — an answer that has to be whole — or the LAST — a log
/// whose final line is the verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Keep {
    Head(usize),
    Tail(usize),
}

/// One pipe of a child as this process saw it: bounded in memory, and
/// explicit about what it did not get.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct PipeTail {
    /// What was kept — at most the bound, never more.
    pub(super) kept: Vec<u8>,
    /// How many bytes came in all.
    pub(super) total: u64,
    /// More came than `kept` may hold. With [`Keep::Head`] that is "too
    /// heavy": nothing was accumulated past the bound (at the bound plus
    /// ONE byte the reading stops keeping, and only counts).
    pub(super) over: bool,
    /// A read failed. (One interrupted by a signal is resumed instead.)
    pub(super) failed: Option<String>,
    /// The pipe's write end was seen closed.
    pub(super) eof: bool,
    /// The supervisor's failure line, ONCE one was seen — kept although the
    /// bytes may be pushed out of `kept` later (issue #16, codex round 9,
    /// finding 9: a 64 KiB stderr tail let later output push an earlier
    /// failure out of the evidence).
    pub(super) failure_seen: Option<String>,
    /// The unfinished last line of the stream so far, for
    /// [`PipeTail::note_failure`] to see lines split across reads.
    pub(super) line_carry: String,
    /// Whether `kept` begins in the middle of a line: the tail overflowed
    /// and the byte before the kept part is not a newline (issue #16, codex
    /// round 10, finding 10). Its first `split('\n')` piece is a fragment
    /// then, and no line — least of all the terminal one — may be read off
    /// it.
    pub(super) kept_starts_mid_line: bool,
}

impl PipeTail {
    /// Whether anything more can arrive: the pipe ended, or cannot be read.
    pub(super) fn finished(&self) -> bool {
        self.eof || self.failed.is_some()
    }

    /// Note the supervisor's failure line, if `chunk` holds one — a line
    /// BEGINNING with "takeover failed" (its own words, not a mention of
    /// them), possibly split across reads.
    pub(super) fn note_failure(&mut self, chunk: &[u8]) {
        if self.failure_seen.is_some() {
            return;
        }
        let text = format!("{}{}", self.line_carry, String::from_utf8_lossy(chunk));
        let mut rest = text.as_str();
        while let Some((line, tail)) = rest.split_once('\n') {
            if let Some(line) = failure_line(line) {
                self.failure_seen = Some(line.to_string());
                return;
            }
            rest = tail;
        }
        // The unfinished line, bounded: a "line" longer than this does not
        // begin with the supervisor's words anywhere that matters.
        self.line_carry = rest.chars().take(512).collect();
    }

    /// The last line at EOF (issue #16, codex round 10, finding 10): a
    /// stream whose final failure line carries no newline still said it.
    /// Nothing else is settled — a read that failed proves nothing about
    /// its last line.
    pub(super) fn settle_last_line(&mut self) {
        if self.failure_seen.is_some() {
            return;
        }
        // `failure_line` removes the line's one trailing CR itself; doing
        // it here as well let an EOF-only `takeover failed\r\r` through
        // (issue #16, codex round 11, finding 8) while the same bytes
        // before a LF were rightly rejected.
        let line = &self.line_carry;
        if let Some(line) = failure_line(line) {
            self.failure_seen = Some(line.to_string());
        }
        self.line_carry.clear();
    }

    /// Pure half of the reader: what one more chunk does.
    pub(super) fn push(&mut self, chunk: &[u8], keep: Keep) {
        self.total += chunk.len() as u64;
        match keep {
            Keep::Head(limit) => {
                if self.total > limit as u64 {
                    self.over = true;
                    return;
                }
                self.kept.extend_from_slice(chunk);
            }
            Keep::Tail(limit) => {
                self.kept.extend_from_slice(chunk);
                let excess = self.kept.len().saturating_sub(limit);
                if excess > 0 {
                    // Whether the kept part now begins at a line start is
                    // decided by the byte just before it (issue #16, codex
                    // round 10, finding 10).
                    self.kept_starts_mid_line = self.kept[excess - 1] != b'\n';
                    self.kept.drain(..excess);
                    self.over = true;
                }
            }
        }
    }
}

/// Read `pipe` until it ends, telling `seen` what the tail looks like
/// after every chunk (the reader thread publishes it; a test keeps the
/// last). A read that fails ends the pipe (said in `PipeTail::failed`);
/// one interrupted by a signal is resumed.
pub(super) fn read_into(
    mut pipe: impl Read,
    keep: Keep,
    watch_failures: bool,
    mut seen: impl FnMut(&PipeTail),
) {
    let mut tail = PipeTail::default();
    let mut chunk = [0u8; 8 * 1024];
    loop {
        let ended = match pipe.read(&mut chunk) {
            Ok(0) => {
                tail.eof = true;
                if watch_failures {
                    tail.settle_last_line();
                }
                true
            }
            Ok(read) => {
                tail.push(&chunk[..read], keep);
                if watch_failures {
                    tail.note_failure(&chunk[..read]);
                }
                false
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                tail.failed = Some(error.to_string());
                true
            }
        };
        seen(&tail);
        if ended {
            return;
        }
    }
}

/// The pipe is read on a thread of its own, so that a flooding or a
/// wedged child never blocks the waiting in [`run_bounded`]. The thread
/// holds nothing but the pipe's read end, and it is NEVER joined past the
/// deadline — this is the whole of the design for a descendant of the
/// child that keeps the write end open: whether that thread ends is up to
/// whoever holds the write end; this process — the upgrader, a command
/// that returns right after its report — does not wait for it, and exits.
/// The lock is taken only between two reads, never across one: the
/// waiting thread looks at the tail while this one may be blocked.
fn read_on_a_thread(pipe: impl Read + Send + 'static, keep: Keep, watch_failures: bool) -> Tail {
    let shared: Tail = std::sync::Arc::new(std::sync::Mutex::new(PipeTail::default()));
    let publish = shared.clone();
    std::thread::spawn(move || {
        read_into(pipe, keep, watch_failures, |tail| {
            *publish
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = tail.clone();
        });
    });
    shared
}

type Tail = std::sync::Arc<std::sync::Mutex<PipeTail>>;

/// What the tail says right now (a copy).
fn tail_of(tail: &Tail) -> PipeTail {
    tail.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// What became of a child run within a deadline ([`run_bounded`]).
pub(super) struct ChildRun {
    /// How the child ended — `None`: it was still running when this
    /// process stopped waiting for it.
    pub(super) status: Option<std::process::ExitStatus>,
    /// The child was still running, or its pipes were still open, when
    /// the deadline passed.
    pub(super) over_deadline: bool,
    /// Asking the kernel for the child's status failed; `status` says
    /// nothing then.
    pub(super) wait_failed: Option<String>,
    /// The child was still running at the deadline and was this process's
    /// own to end: it WAS asked to end (`AtDeadline::EndAndReap`), and
    /// `status` is what the bounded reap made of that — `None`: the exit
    /// was not confirmed ([`ChildRun::exit_unconfirmed`]).
    pub(super) ended_at_deadline: bool,
    /// The child was asked to end at the deadline, and its exit was NOT
    /// confirmed within the reap wait (issue #16, codex round 9, finding
    /// 8). It may still be running.
    pub(super) exit_unconfirmed: bool,
    pub(super) pid: u32,
    pub(super) out: PipeTail,
    pub(super) err: PipeTail,
}

/// What to do with a child that is still running when the deadline passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AtDeadline {
    /// End it, and reap it: a child this process started for its own
    /// information (the plan query).
    EndAndReap,
    /// Leave it exactly as it is: it is not this process's to end (the
    /// takeover supervisor — see `move_transport_within`).
    Leave,
}

/// Run `command` with both its pipes read, and wait for it within ONE
/// deadline (issue #16, codex round 8, P1) — the child's exit, the end of
/// both pipes and the reading all count against it. A child that exits
/// while a descendant of its own holds a write end is the ordinary
/// lifecycle of a process that starts a daemon; it used to wedge the
/// upgrader in a `join` without end. Now the waiting simply stops at the
/// deadline: [`ChildRun::over_deadline`] says so, and the caller decides
/// what that is worth. Only starting the child can fail here.
pub(super) fn run_bounded(
    command: &mut Command,
    keep: Keep,
    limit: std::time::Duration,
    at_deadline: AtDeadline,
) -> Result<ChildRun, std::io::Error> {
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let out = read_on_a_thread(child.stdout.take().expect("stdout is piped"), keep, false);
    let err = read_on_a_thread(child.stderr.take().expect("stderr is piped"), keep, true);
    let pid = child.id();
    let deadline = std::time::Instant::now() + limit;
    let mut wait_failed = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(error) => {
                // Nothing is known about the child now; wait out the
                // deadline like for a running one, and say why.
                wait_failed = Some(error.to_string());
                break None;
            }
        }
    };
    // The wrap-up: output still in the pipes, and a descendant of the
    // child's own holding a write end — waited for until the SAME
    // deadline, and no longer.
    while !(tail_of(&out).finished() && tail_of(&err).finished())
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let (out, err) = (tail_of(&out), tail_of(&err));
    let pipes_open = !(out.finished() && err.finished());
    let over_deadline = status.is_none() || pipes_open;
    let ended_at_deadline = status.is_none() && matches!(at_deadline, AtDeadline::EndAndReap);
    let mut status = status;
    let mut exit_unconfirmed = false;
    if ended_at_deadline {
        // This process's own child: it does not outlive the query — as
        // long as it still IS this process's child to wait for (issue #16,
        // codex round 10, finding 8): once `wait` reports ECHILD the
        // number no longer proves whose process it is, and `Child::kill`'s
        // signal could reach a recycled one. Then nothing is signalled and
        // the exit is reported unconfirmed.
        match end_at_deadline(&mut child, pid, wait_failed.as_deref()) {
            DeadlineEnd::Confirmed(reaped) => status = Some(reaped),
            DeadlineEnd::Unconfirmed => exit_unconfirmed = true,
        }
    }
    Ok(ChildRun {
        over_deadline,
        status,
        wait_failed,
        ended_at_deadline,
        exit_unconfirmed,
        pid,
        out,
        err,
    })
}

/// How long a plan query that was asked to end gets to be confirmed gone
/// (issue #16, codex round 9, finding 8).
pub(super) const QUERY_REAP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What the end-at-deadline step could establish.
pub(super) enum DeadlineEnd {
    /// The child was ended and its exit reaped.
    Confirmed(std::process::ExitStatus),
    /// Whether the child is still the one this process started cannot be
    /// told, or it did not go within the bound: nothing may be signalled,
    /// and the exit is reported unconfirmed.
    Unconfirmed,
}

/// End the plan query at its deadline — through the object this process
/// holds (`Child::kill`, never by the number alone) — and reap it within
/// [`QUERY_REAP_WAIT`].
///
/// When `wait_failed` says the wait ownership is gone (ECHILD: something
/// else reaped it, or SIGCHLD was left ignored), the number may already
/// name another process, so it is NOT signalled (issue #16, codex round
/// 10, finding 8): the upgrade says the exit is unconfirmed instead.
pub(super) fn end_at_deadline(
    child: &mut std::process::Child,
    pid: u32,
    wait_failed: Option<&str>,
) -> DeadlineEnd {
    if let Some(why) = wait_failed {
        tracing::warn!(
            "the plan query (pid {pid}) is no longer this process's child to wait for \
             ({why}); it was NOT signalled and its exit is unconfirmed"
        );
        return DeadlineEnd::Unconfirmed;
    }
    if let Err(error) = child.kill() {
        tracing::warn!("the plan query (pid {pid}) could not be ended: {error}");
    }
    let reap_deadline = std::time::Instant::now() + QUERY_REAP_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(reaped)) => return DeadlineEnd::Confirmed(reaped),
            Ok(None) => {
                if std::time::Instant::now() >= reap_deadline {
                    tracing::warn!(
                        "the plan query (pid {pid}) was asked to end and its exit was not \
                         confirmed within {QUERY_REAP_WAIT:?}"
                    );
                    return DeadlineEnd::Unconfirmed;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(error) => {
                tracing::warn!(
                    "the plan query (pid {pid}) could not be reaped after it was ended: {error}"
                );
                return DeadlineEnd::Unconfirmed;
            }
        }
    }
}

/// How the transport move went, by the takeover supervisor's own report
/// (issue #16, codex round 7, P2 — the upgrade used to print "moved" from
/// the plan, before any takeover had even started).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TransportMove {
    /// The supervisor's LAST line was exactly "takeover complete", it
    /// exited 0, and it reported no failure: its READY.
    Moved,
    /// The supervisor's last line said the move was parked (the server
    /// denied this agent as inactive). Nothing was moved.
    Parked,
    /// Started, but nothing that may be relied on arrived — the string
    /// says what did. What the transport that was running does now is not
    /// known from this.
    Unconfirmed(String),
    /// The supervisor reported a failure AND exited with it (its reason,
    /// when it gave one).
    Failed(String),
}

/// How long the upgrader WAITS for the takeover supervisor's verdict. The
/// supervisor bounds itself (25s by default; the worker's handshake 20s —
/// both can be overridden in its environment), and this is the margin
/// above that. It is a limit on this process's waiting and on nothing
/// else: a supervisor still running when it passes is left running
/// (issue #16, codex round 8, P1 — it used to be killed here, together
/// with the report of a move its worker may have been completing). The
/// supervisor's own limits are independent of this one; set above it,
/// the upgrade says the move was not confirmed and lets the supervisor
/// finish on its own.
const TAKEOVER_REPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(35);

/// How much of each of the supervisor's pipes is kept: its LAST bytes —
/// the verdict is the final line, and a long log must not push it out.
pub(super) const TAKEOVER_KEEP: usize = 64 * 1024;

/// Run `omtc takeover` (the supervisor) as a child and wait for its
/// verdict. The supervisor prints one terminal line — READY ("takeover
/// complete"), "parked", "still in progress" or its failure — and bounds
/// itself; this only adds the margin, within one deadline for the
/// supervisor's exit and the end of its output alike (`run_bounded`).
pub(super) fn move_transport(exec_path: &std::path::Path, args: &[&str]) -> TransportMove {
    move_transport_within(exec_path, args, TAKEOVER_REPORT_TIMEOUT)
}

/// [`move_transport`] with the wait spelled out (the tests give the
/// stand-in far less than production does).
pub(super) fn move_transport_within(
    exec_path: &std::path::Path,
    args: &[&str],
    wait: std::time::Duration,
) -> TransportMove {
    let mut command = Command::new(exec_path);
    command.args(args);
    let run = match run_bounded(&mut command, Keep::Tail(TAKEOVER_KEEP), wait, AtDeadline::Leave) {
        Ok(run) => run,
        Err(err) => return TransportMove::Failed(format!("starting it failed: {err}")),
    };
    if let Some(why) = &run.wait_failed {
        return TransportMove::Failed(format!("waiting for it failed: {why}"));
    }
    let Some(status) = run.status else {
        // Still running when this process stopped waiting — and left
        // running. Two states are spoken of here, because there are two:
        // the supervisor, which this saw, and the worker it started, which
        // this did not.
        return TransportMove::Unconfirmed(format!(
            "the supervisor (pid {}) was still running {}s after it was started and was left \
             running; the worker it started may be moving the transport at this moment — \
             whether it did is not known here",
            run.pid,
            wait.as_secs()
        ));
    };
    takeover_verdict(&run.out, &run.err, status.success())
}

/// The takeover supervisor's words, read as a [`TransportMove`] (pure).
/// The supervisor prints its terminal line on stdout ("takeover complete",
/// "takeover parked: …", "takeover still in progress; detaching — …") and
/// its failures on stderr ("takeover failed: …").
///
/// "Moved" needs all three (issue #16, codex round 8, P2): the LAST
/// non-empty line of stdout is exactly "takeover complete", the exit is 0,
/// and stderr reports no failure. A success word somewhere else in the
/// output — or with a failing exit, or next to a reported failure — is
/// not a READY but a contradiction, and is reported as one. Any line
/// CONTAINING the words used to do, read before the exit code and the
/// stderr were.
pub(super) fn takeover_verdict(out: &PipeTail, err: &PipeTail, success: bool) -> TransportMove {
    use TransportMove::{Failed, Moved, Parked, Unconfirmed};
    let last = terminal_line(out);
    let failed = err.failure_seen.clone();
    // The evidence is complete only when BOTH streams were seen to end
    // (issue #16, codex round 9, finding 9): a line that has arrived over a
    // stream still open is not known to be the last one, and a partial one
    // may be a prefix of another.
    let complete = out.eof && err.eof;
    let ready = terminal_is(last.as_deref(), "takeover complete");
    if ready && success && failed.is_none() && complete {
        return Moved;
    }
    if let Some(reason) = failed {
        // The supervisor's own report of a failure. With the failing exit
        // that goes with it, that is the verdict; without it, the two
        // statements contradict each other.
        return if success {
            Unconfirmed(format!(
                "it reported a failure ({reason}) but exited 0, its last line being {:?}",
                last.unwrap_or_default()
            ))
        } else if terminal_says(last.as_deref(), "takeover complete") {
            Failed(format!("{reason} (its stdout ended with \"takeover complete\" all the same)"))
        } else {
            Failed(reason)
        };
    }
    let exited = if success {
        "exited 0"
    } else {
        "exited with an error"
    };
    if let Some(line) = last
        .as_deref()
        .filter(|line| terminal_says(Some(line), "takeover parked"))
    {
        return if success {
            Parked
        } else {
            Unconfirmed(format!("it printed {line:?} but {exited}"))
        };
    }
    if let Some(line) = last
        .as_deref()
        .filter(|line| terminal_says(Some(line), "takeover still in progress"))
    {
        return if success {
            Unconfirmed(format!(
                "{line} — the supervisor detached; the worker it started, not the supervisor, \
                 is doing the move, and whether it finished is not known here"
            ))
        } else {
            Unconfirmed(format!("it printed {line:?} but {exited}"))
        };
    }
    // Here "takeover complete" only remains with a failing exit, an open
    // stream, or a failure reported — all said, none taken for READY.
    if ready {
        if !success {
            return Unconfirmed(
                "it printed \"takeover complete\" but exited with an error".to_string(),
            );
        }
        return Unconfirmed(format!(
            "it printed \"takeover complete\", but {} — the answer is not known to be \
             complete",
            unread_streams(out, err).unwrap_or_else(|| "its exit could not be confirmed".to_string())
        ));
    }
    let not_ended = unread_streams(out, err);
    match (last.as_deref(), success) {
        (Some(line), true) => Unconfirmed(format!(
            "it exited 0 without a verdict line (its last line was {line:?}){}",
            not_ended.map(|why| format!(", and {why}")).unwrap_or_default()
        )),
        (Some(line), false) => Failed(format!(
            "it exited with an error without a verdict line (its last line was {line:?})"
        )),
        (None, true) => Unconfirmed(format!(
            "it exited 0 without a verdict line{}",
            not_ended.map(|why| format!(", and {why}")).unwrap_or_default()
        )),
        (None, false) => Failed("it exited with an error without a verdict line".to_string()),
    }
}

/// Which of the supervisor's streams were not seen to end, and why —
/// `None` when both were (issue #16, codex round 9, finding 9).
fn unread_streams(out: &PipeTail, err: &PipeTail) -> Option<String> {
    let mut why = Vec::new();
    for (name, tail) in [("stdout", out), ("stderr", err)] {
        match (&tail.failed, tail.eof) {
            (Some(error), _) => why.push(format!("its {name} could not be read ({error})")),
            (None, false) => why.push(format!("its {name} was still open")),
            (None, true) => {}
        }
    }
    (!why.is_empty()).then(|| why.join("; "))
}

/// The supervisor's terminal line: the LAST non-empty line of stdout
/// (pure). Line syntax, defined once here (issue #16, codex round 10,
/// finding 10):
///
/// * lines are separated by `\n`; ONE trailing `\r` per line (CRLF, or a
///   final line the supervisor ended with `\r`) is not part of the line;
/// * no other whitespace is trimmed — `"takeover complete "` with a space
///   is a different line and is NOT READY, and a whitespace-only line is
///   the terminal line;
/// * when the kept tail begins in the middle of a line (it overflowed),
///   that first fragment is no line and is dropped: a truncated
///   `…takeover complete` is not the success line.
pub(super) fn terminal_line(tail: &PipeTail) -> Option<String> {
    let text = String::from_utf8_lossy(&tail.kept);
    let mut lines: Vec<&str> = text.split('\n').map(strip_one_cr).collect();
    if tail.kept_starts_mid_line && !lines.is_empty() {
        lines.remove(0);
    }
    lines
        .into_iter()
        .rev()
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// One trailing `\r` (a CRLF's, or the end of a `\r`-terminated final
/// line) is not part of the line; nothing else is trimmed.
fn strip_one_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// The supervisor's failure line, as this upgrade defines it: the line
/// BEGINS with `takeover failed` (as the word pair, alone or followed by
/// its `:` details) — no leading whitespace, no mention inside a sentence.
fn failure_line(line: &str) -> Option<&str> {
    let line = strip_one_cr(line);
    line.strip_prefix("takeover failed")
        .filter(|rest| rest.is_empty() || rest.starts_with(':'))
        .map(|_| line)
}

/// Whether the terminal line is EXACTLY `line` — the supervisor's READY
/// is a line of its own (issue #16, codex round 9, finding 9: it used to
/// accept `takeover complete: …` and `takeover complete; …`, which the
/// READY never writes).
fn terminal_is(last: Option<&str>, line: &str) -> bool {
    last == Some(line)
}

/// Whether the terminal line is `head` followed by its details (`head: …`,
/// `head; …`) — never a longer line that merely contains the words. For
/// the parked / still-in-progress lines, whose details are their own.
fn terminal_says(last: Option<&str>, head: &str) -> bool {
    last.is_some_and(|line| {
        line == head
            || line
                .strip_prefix(head)
                .is_some_and(|rest| rest.starts_with(':') || rest.starts_with(';'))
    })
}
