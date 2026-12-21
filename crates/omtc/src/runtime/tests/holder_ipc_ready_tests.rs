use omtc_lib::holder::HolderMessage;
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::thread;

#[test]
fn holder_port_file_ready_rejects_stale_windows_port_file() {
    let temp = tempfile::TempDir::new().unwrap();
    let port_path = temp.path().join("pty.port");
    std::fs::write(&port_path, "1\nstale-token\n").unwrap();

    assert!(
        !super::holder_port_file_ready(&port_path),
        "stale port file must not be treated as a ready holder"
    );
}

#[test]
fn holder_port_file_ready_rejects_unrelated_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let temp = tempfile::TempDir::new().unwrap();
    let port_path = temp.path().join("pty.port");
    std::fs::write(&port_path, format!("{port}\nlive-token\n")).unwrap();

    assert!(
        !super::holder_port_file_ready(&port_path),
        "random listener must not be treated as a ready holder"
    );
}

#[test]
fn holder_port_file_ready_accepts_holder_protocol_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let temp = tempfile::TempDir::new().unwrap();
    let port_path = temp.path().join("pty.port");
    std::fs::write(&port_path, format!("{port}\nlive-token\n")).unwrap();

    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        // issue #16 W3-02: the probe asks for proof of the token
        // first and only sends the token after a valid one.
        let mut challenge_line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut challenge_line).unwrap();
        let challenge: HolderMessage = serde_json::from_str(&challenge_line).unwrap();
        assert_eq!(challenge.msg_type, "auth_challenge");
        let proof = serde_json::to_string(&HolderMessage {
            msg_type: "auth_proof".into(),
            proof: Some(omtc_lib::holder::holder_auth_proof(
                "live-token",
                &challenge.nonce.unwrap(),
            )),
            ..Default::default()
        })
        .unwrap()
            + "\n";
        std::io::Write::write_all(&mut writer, proof.as_bytes()).unwrap();

        let mut auth_line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut auth_line).unwrap();
        let auth: HolderMessage = serde_json::from_str(&auth_line).unwrap();
        assert_eq!(auth.msg_type, "auth");
        assert_eq!(auth.token.as_deref(), Some("live-token"));

        let mut list_line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut list_line).unwrap();
        let list: HolderMessage = serde_json::from_str(&list_line).unwrap();
        assert_eq!(list.msg_type, "list");

        let reply = serde_json::to_string(&HolderMessage {
            msg_type: "list_result".into(),
            sessions: Vec::new(),
            recently_exited: Vec::new(),
            ..Default::default()
        })
        .unwrap()
            + "\n";
        std::io::Write::write_all(&mut writer, reply.as_bytes()).unwrap();
    });

    assert!(
        super::holder_port_file_ready(&port_path),
        "holder protocol listener must be treated as a ready holder"
    );
    handle.join().unwrap();
}

#[cfg(unix)]
#[test]
fn holder_ipc_ready_rejects_stale_unix_socket_path() {
    let temp = tempfile::TempDir::new().unwrap();
    let sock_path = temp.path().join("pty.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    drop(listener);

    assert!(
        !super::holder_ipc_ready(&sock_path),
        "stale unix socket path must not be treated as a ready holder"
    );
}

#[cfg(unix)]
#[test]
fn holder_ipc_ready_accepts_live_unix_holder_protocol_listener() {
    let temp = tempfile::TempDir::new().unwrap();
    let sock_path = temp.path().join("pty.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;

        let mut list_line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut list_line).unwrap();
        let list: HolderMessage = serde_json::from_str(&list_line).unwrap();
        assert_eq!(list.msg_type, "list");

        let reply = serde_json::to_string(&HolderMessage {
            msg_type: "list_result".into(),
            sessions: Vec::new(),
            recently_exited: Vec::new(),
            ..Default::default()
        })
        .unwrap()
            + "\n";
        std::io::Write::write_all(&mut writer, reply.as_bytes()).unwrap();
    });

    assert!(
        super::holder_ipc_ready(&sock_path),
        "holder protocol unix listener must be treated as a ready holder"
    );
    handle.join().unwrap();
}

#[test]
fn only_the_answer_to_list_counts_as_an_answer() {
    use super::{read_list_answer, HolderProbe};
    let answer = |lines: &[&str]| {
        let mut cursor = std::io::Cursor::new(lines.concat().into_bytes());
        read_list_answer(&mut cursor, &mut |_| Ok(()))
    };
    assert_eq!(
        answer(&[
            "{\"type\":\"output\",\"session_id\":\"s\",\"data\":\"x\"}\n",
            "{\"type\":\"status\",\"session_id\":\"s\",\"running\":true}\n",
            "{\"type\":\"list_result\",\"sessions\":[]}\n",
        ]),
        HolderProbe::Ready,
        "the broadcasts are skipped and the list_result is the answer"
    );
    assert_eq!(
        answer(&["{\"type\":\"output\",\"session_id\":\"s\",\"data\":\"x\"}\n"]),
        HolderProbe::NoAnswer,
        "a broadcast is not the answer; the request stays unanswered"
    );
    assert_eq!(answer(&["not a holder message\n"]), HolderProbe::NoAnswer);
    assert_eq!(answer(&[]), HolderProbe::NoAnswer, "EOF answers nothing");
}

/// A peer that says everything it will say only after `delay`.
struct LateLine {
    data: Vec<u8>,
    delay: std::time::Duration,
    delayed: bool,
    pos: usize,
}

impl std::io::Read for LateLine {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !self.delayed {
            std::thread::sleep(self.delay);
            self.delayed = true;
        }
        let take = buf.len().min(self.data.len() - self.pos);
        buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
        self.pos += take;
        Ok(take)
    }
}

/// One run of [`super::read_list_answer_until`] against a peer that
/// sends `data` after `delay`, with `budget` until the deadline.
fn list_answer(
    data: &[u8],
    delay: std::time::Duration,
    budget: std::time::Duration,
) -> super::HolderProbe {
    use super::read_list_answer_until;
    use std::time::Instant;
    let mut reader = std::io::BufReader::new(LateLine {
        data: data.to_vec(),
        delay,
        delayed: false,
        pos: 0,
    });
    let mut arm = |_| Ok(());
    read_list_answer_until(&mut reader, &mut arm, Instant::now() + budget)
}

#[test]
fn list_answer_that_completes_after_the_deadline_is_late() {
    use super::HolderProbe;
    assert_eq!(
        list_answer(
            b"{\"type\":\"list_result\",\"sessions\":[]}\n",
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(5)
        ),
        HolderProbe::NoAnswer,
        "a complete line that only arrived after the deadline is late"
    );
}

#[test]
fn list_answer_needs_its_newline_frame() {
    use super::HolderProbe;
    assert_eq!(
        list_answer(
            b"{\"type\":\"list_result\",\"sessions\":[]}",
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(2)
        ),
        HolderProbe::NoAnswer,
        "EOF before the newline is an incomplete frame"
    );
}

#[test]
fn list_answer_stops_at_a_protocol_error() {
    use super::HolderProbe;
    assert_eq!(
        list_answer(
            b"{\"type\":\"error\",\"error\":\"bad request\"}\n\
              {\"type\":\"list_result\",\"sessions\":[]}\n",
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(2)
        ),
        HolderProbe::NoAnswer,
        "an explicit protocol error is not read past"
    );
}

/// issue #16, codex round 12 (finding 7): one reply line is bounded —
/// the handshake's 16 KiB cap was too small for a session list, but
/// an unauthenticated peer still cannot make the probe buffer without
/// limit.
#[test]
fn list_answer_line_is_capped() {
    use super::{HolderProbe, MAX_LIST_LINE_BYTES};
    // A VALID list_result over the cap: the old `read_line` would
    // parse it and answer Ready.
    let mut oversized =
        b"{\"type\":\"list_result\",\"sessions\":[],\"data\":\"".to_vec();
    oversized.extend(std::iter::repeat_n(b'x', MAX_LIST_LINE_BYTES));
    oversized.extend_from_slice(b"\"}\n");
    assert_eq!(
        list_answer(&oversized, std::time::Duration::ZERO, std::time::Duration::from_secs(2)),
        HolderProbe::NoAnswer,
        "an over-long line is refused at the cap"
    );
}

#[test]
fn list_answer_frame_ends_at_the_first_newline() {
    use super::HolderProbe;
    assert_eq!(
        list_answer(
            b"{\"type\":\"list_result\",\"sessions\":[]}\n{\"type\":\"output\"}\n",
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(2)
        ),
        HolderProbe::Ready,
        "the first newline ends the answer frame"
    );
}

#[test]
fn list_answer_reads_are_armed_with_the_remaining_budget() {
    use super::{HolderProbe, read_list_answer_until};
    use std::io::Read;
    use std::time::{Duration, Instant};

    struct Unreadable;
    impl Read for Unreadable {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            panic!("a read must not start when the wait cannot be bounded")
        }
    }
    impl std::io::BufRead for Unreadable {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            panic!("a read must not start when the wait cannot be bounded")
        }
        fn consume(&mut self, _amount: usize) {}
    }
    let mut armed = 0;
    let outcome = read_list_answer_until(
        &mut Unreadable,
        &mut |_| {
            armed += 1;
            Err(std::io::Error::other("the socket cannot be bounded"))
        },
        Instant::now() + Duration::from_secs(2),
    );
    assert_eq!(outcome, HolderProbe::NoAnswer);
    assert_eq!(armed, 1, "the arm was asked before the first read, and failed it");

    let mut waits = Vec::new();
    let mut cursor = std::io::Cursor::new(
        b"{\"type\":\"output\",\"session_id\":\"s\",\"data\":\"x\"}\n\
          {\"type\":\"list_result\",\"sessions\":[]}\n"
            .to_vec(),
    );
    let outcome = read_list_answer_until(
        &mut cursor,
        &mut |wait| {
            waits.push(wait);
            Ok(())
        },
        Instant::now() + Duration::from_millis(500),
    );
    assert_eq!(outcome, HolderProbe::Ready);
    assert_eq!(waits.len(), 2, "one arm per underlying read (two frames)");
    assert!(
        waits.iter().all(|wait| *wait > Duration::ZERO && *wait <= super::PROBE_IO_TIMEOUT),
        "each read is bounded by the remaining budget, at most one IO timeout: {waits:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_unix_holder_that_broadcasts_first_is_still_heard_by_its_list_answer() {
    let temp = tempfile::TempDir::new().unwrap();
    let sock_path = temp.path().join("pty.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut list_line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut list_line).unwrap();
        let list: HolderMessage = serde_json::from_str(&list_line).unwrap();
        assert_eq!(list.msg_type, "list");
        std::io::Write::write_all(
            &mut writer,
            b"{\"type\":\"output\",\"session_id\":\"s\",\"data\":\"noise\"}\n",
        )
        .unwrap();
        std::io::Write::write_all(
            &mut writer,
            b"{\"type\":\"list_result\",\"sessions\":[]}\n",
        )
        .unwrap();
    });
    assert!(
        super::holder_ipc_ready(&sock_path),
        "the broadcast is no answer, the list_result after it is"
    );
    handle.join().unwrap();

    // And a holder that sends only a broadcast then closes: no answer.
    let sock_path = temp.path().join("pty2.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut list_line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut list_line).unwrap();
        std::io::Write::write_all(
            &mut stream,
            b"{\"type\":\"output\",\"session_id\":\"s\",\"data\":\"noise\"}\n",
        )
        .unwrap();
        drop(stream);
    });
    assert!(
        !super::holder_ipc_ready(&sock_path),
        "a broadcast and then EOF answer nothing"
    );
    handle.join().unwrap();
}

#[test]
fn probe_port_file_reports_no_answer_when_the_listener_drops_the_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let temp = tempfile::TempDir::new().unwrap();
    let port_path = temp.path().join("pty.port");
    std::fs::write(&port_path, format!("{port}\nlive-token\n")).unwrap();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        drop(stream);
    });

    assert_eq!(
        super::probe_port_file(&port_path),
        super::HolderProbe::NoAnswer,
        "a dropped probe is not evidence of a dead listener"
    );
    handle.join().unwrap();
}

#[test]
fn probe_port_file_takes_only_a_missing_port_file_as_listener_gone() {
    let temp = tempfile::TempDir::new().unwrap();
    assert_eq!(
        super::probe_port_file(&temp.path().join("missing.port")),
        super::HolderProbe::ListenerGone
    );

    for (name, content) in [
        ("no port line", "not-a-port\n".to_string()),
        ("empty file", String::new()),
        ("port line blank", "  \n12345\n".to_string()),
        ("port line is the token", "live-token\n".to_string()),
        ("port out of range", "70000\ntoken\n".to_string()),
    ] {
        let path = temp.path().join("record.port");
        std::fs::write(&path, content).unwrap();
        assert_eq!(
            super::probe_port_file(&path),
            super::HolderProbe::NoAnswer,
            "{name}"
        );
    }

    // A read error that is not "missing": a directory where the record
    // should be. Transient for a real holder (AV scanner, permissions).
    assert_eq!(
        super::probe_port_file(temp.path()),
        super::HolderProbe::NoAnswer,
        "a record that cannot be read is not a missing listener"
    );
}

#[test]
fn probe_port_file_does_not_take_a_refused_connect_as_listener_gone() {
    // Port 1 (tcpmux): nothing listens there in the test environment.
    // A saturated listen backlog (a connection flood) surfaces as a
    // refusal too — when the OS listener check confirms a listener is
    // still present (Some(true)) or cannot tell (None), refusal MUST stay
    // NoAnswer. When the OS listener check proves no socket is listening
    // (Some(false), Windows stale pty.port after crash/reboot/upgrade),
    // it reports ListenerGone so the seat can self-heal.
    let temp = tempfile::TempDir::new().unwrap();
    let refused = temp.path().join("refused.port");
    std::fs::write(&refused, "1\nstale-token\n").unwrap();
    assert_eq!(
        super::probe_port_file_with_listener_check(
            &refused,
            omtc_lib::uds_client::peer_facts_of_blocking,
            |_| Some(true),
        ),
        super::HolderProbe::NoAnswer,
        "refusal while a listener exists (backlog flood) must stay NoAnswer"
    );
    assert_eq!(
        super::probe_port_file_with_listener_check(
            &refused,
            omtc_lib::uds_client::peer_facts_of_blocking,
            |_| None,
        ),
        super::HolderProbe::NoAnswer,
        "refusal when listener state is unknown must stay NoAnswer"
    );
    assert_eq!(
        super::probe_port_file_with_listener_check(
            &refused,
            omtc_lib::uds_client::peer_facts_of_blocking,
            |_| Some(false),
        ),
        super::HolderProbe::ListenerGone,
        "refusal when OS confirms no listener on the port must report ListenerGone"
    );
}

#[test]
fn probe_never_leaks_the_token_to_an_unproven_peer() {
    use std::io::Write as _;
    use std::time::Duration;

    let impostors: [(&str, String); 3] = [
        (
            "a proof computed without the token",
            format!(
                "{{\"type\":\"auth_proof\",\"proof\":\"{}\"}}\n",
                "0".repeat(64)
            ),
        ),
        (
            "a line that is not a holder message",
            "{\"junk\":true}\n".to_string(),
        ),
        // The token-first design's acknowledgement: not a proof.
        ("a bare auth_ok", "{\"type\":\"auth_ok\"}\n".to_string()),
    ];
    for (name, reply) in impostors {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let temp = tempfile::TempDir::new().unwrap();
        let port_path = temp.path().join("pty.port");
        std::fs::write(&port_path, format!("{port}\nlive-token\n")).unwrap();
        let peer = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let _ = reader.get_ref().set_read_timeout(Some(Duration::from_millis(400)));
            let mut first = String::new();
            std::io::BufRead::read_line(&mut reader, &mut first).unwrap();
            let mut stream = stream;
            stream.write_all(reply.as_bytes()).unwrap();
            // EOF = the probe hung up; anything else is a leak.
            let mut more = String::new();
            let _ = std::io::BufRead::read_line(&mut reader, &mut more);
            format!("{first}{more}")
        });

        assert_eq!(
            super::probe_port_file(&port_path),
            super::HolderProbe::NoAnswer,
            "{name}: an unproven peer must not pass the probe"
        );
        let seen = peer.join().unwrap();
        assert!(
            !seen.contains("live-token"),
            "{name}: the token leaked to an unproven peer: {seen}"
        );
        assert!(
            seen.contains("auth_challenge"),
            "{name}: the probe must start with a challenge: {seen}"
        );
    }
}

#[test]
fn probe_does_not_fall_back_to_token_first_with_an_old_holder() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let temp = tempfile::TempDir::new().unwrap();
    let port_path = temp.path().join("pty.port");
    std::fs::write(&port_path, format!("{port}\nlive-token\n")).unwrap();
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        std::io::BufRead::read_line(&mut reader, &mut first).unwrap();
        first
        // `stream` drops here: the old holder's "auth failed, closing".
    });

    assert_eq!(
        super::probe_port_file(&port_path),
        super::HolderProbe::NoAnswer,
        "a holder that cannot prove itself must not pass the probe"
    );
    assert!(
        peer.join().unwrap().contains("auth_challenge"),
        "the probe must lead with the challenge, not the token"
    );
}

#[test]
fn probe_ignores_a_port_record_without_a_token() {
    use std::io::Write as _;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let temp = tempfile::TempDir::new().unwrap();
    let port_path = temp.path().join("pty.port");

    for (name, record) in [
        ("port only", format!("{port}\n")),
        ("port and a blank token line", format!("{port}\n   \n")),
    ] {
        std::fs::write(&port_path, record).unwrap();
        // An impostor playing a perfectly willing holder.
        let impostor = {
            let listener = listener.try_clone().unwrap();
            listener.set_nonblocking(true).unwrap();
            thread::spawn(move || -> Option<String> {
                let deadline = std::time::Instant::now() + Duration::from_millis(600);
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                            let mut line = String::new();
                            let _ = std::io::BufRead::read_line(&mut reader, &mut line);
                            let mut stream = stream;
                            let _ = stream.write_all(
                                b"{\"type\":\"list_result\",\"sessions\":[],\"recently_exited\":[]}\n",
                            );
                            return Some(line);
                        }
                        Err(_) if std::time::Instant::now() < deadline => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => return None,
                    }
                }
            })
        };

        assert_eq!(
            super::probe_port_file(&port_path),
            super::HolderProbe::NoAnswer,
            "{name}: an endpoint that cannot be verified is never ready"
        );
        let seen = impostor.join().unwrap();
        assert!(
            seen.is_none(),
            "{name}: the probe connected to an unverified endpoint and sent {seen:?}"
        );
    }
}

#[test]
fn probe_with_retry_retries_only_no_answer() {
    use super::HolderProbe::{ListenerGone, NoAnswer, Ready};
    use std::cell::Cell;

    // No answer twice, then the holder answers: a momentarily busy
    // holder must be picked up, not declared dead.
    let calls = Cell::new(0);
    let probed = super::probe_with_retry(|| {
        calls.set(calls.get() + 1);
        match calls.get() {
            1 | 2 => NoAnswer,
            _ => Ready,
        }
    });
    assert_eq!(probed, Ready);
    assert_eq!(calls.get(), 3);

    let calls = Cell::new(0);
    assert_eq!(
        super::probe_with_retry(|| {
            calls.set(calls.get() + 1);
            NoAnswer
        }),
        NoAnswer
    );
    assert_eq!(calls.get(), 3, "one probe plus two retries");

    // A dead endpoint is settled evidence — no retry, no added delay.
    let calls = Cell::new(0);
    assert_eq!(
        super::probe_with_retry(|| {
            calls.set(calls.get() + 1);
            ListenerGone
        }),
        ListenerGone
    );
    assert_eq!(calls.get(), 1);
}

#[cfg(unix)]
#[test]
fn probe_unix_socket_distinguishes_dropped_from_stale() {
    let temp = tempfile::TempDir::new().unwrap();
    let sock_path = temp.path().join("pty.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        drop(stream);
    });
    assert_eq!(
        super::probe_holder_once(&sock_path),
        super::HolderProbe::NoAnswer
    );
    handle.join().unwrap();

    let stale = temp.path().join("stale.sock");
    drop(UnixListener::bind(&stale).unwrap());
    assert_eq!(
        super::probe_holder_once(&stale),
        super::HolderProbe::ListenerGone
    );
}
