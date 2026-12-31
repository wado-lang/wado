//! E2E tests for `wado serve`: per-request timeout and graceful shutdown.
//!
//! These tests spawn the `wado` binary, drive it over a real TCP socket, and
//! send Unix signals — none of which port to Windows, so the file is gated
//! `#[cfg(unix)]`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::common::{project_root, wado_process};

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Parse the kernel-assigned port out of the server's startup banner
/// (`HTTP server listening on http://127.0.0.1:PORT/`).
fn parse_listening_port(stderr: &str) -> Option<u16> {
    let line = stderr
        .lines()
        .find(|l| l.contains("listening on http://"))?;
    line.rsplit_once(':')?.1.trim_end_matches('/').parse().ok()
}

/// Drop guard that kills the spawned server on test exit so a panic
/// mid-test doesn't leak a process holding the listening port.
struct ServerGuard {
    child: Child,
}

impl ServerGuard {
    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Spawn `wado serve` on a free port using `fixture` (relative to
/// `wado-cli/tests/fixtures`), wait for the listening socket to accept
/// connections, and return the guard, the bound port, and a handle to the
/// captured stderr buffer.
///
/// stderr is drained on a background thread so the child never blocks on a
/// full pipe; the captured text is also used for assertions on shutdown
/// messages.
//
// `clippy::zombie_processes` flags `cmd.spawn()` returning a `Child` that
// isn't `wait()`-ed on every code path, but `ServerGuard::drop` reliably
// calls `kill()` + `wait()` — clippy doesn't see across the type boundary.
#[allow(clippy::zombie_processes)]
fn start_serve(fixture: &str, extra_args: &[&str]) -> (ServerGuard, u16, Arc<Mutex<String>>) {
    // Bind a kernel-assigned port (`:0`) inside the server process itself.
    // Pre-reserving a port in the test and letting the child re-bind it
    // leaves a TOCTOU window in which a parallel test can grab the same
    // port — so one test's client connects to another test's server and
    // sees a spurious connection reset when that server is torn down.
    let mut cmd = wado_process(&project_root());
    cmd.arg("serve")
        .arg("--addr")
        .arg("127.0.0.1:0")
        .arg("-O0")
        .arg("--log-level")
        .arg("off")
        .args(extra_args)
        .arg(fixture_path(fixture))
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("failed to spawn wado serve");

    // Drain stderr so the kernel pipe buffer never fills, and capture the
    // text for assertions and for the listening-port banner.
    let stderr = child.stderr.take().unwrap();
    let stderr_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    {
        let buf = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let mut guard = buf.lock().unwrap();
                guard.push_str(&line);
                guard.push('\n');
            }
        });
    }

    // Compile time at -O0 is a few seconds; 60s is generous for slow CI.
    let deadline = Instant::now() + Duration::from_mins(1);
    loop {
        let listening_port = parse_listening_port(&stderr_buf.lock().unwrap());
        if let Some(port) = listening_port {
            // The banner is printed right after `bind`, so the socket is
            // already accepting; one confirming connect keeps the
            // contract that callers may connect immediately on return.
            let socket_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
            while Instant::now() < deadline {
                if TcpStream::connect_timeout(&socket_addr, Duration::from_millis(200)).is_ok() {
                    return (ServerGuard { child }, port, stderr_buf);
                }
                if let Ok(Some(status)) = child.try_wait() {
                    let captured = stderr_buf.lock().unwrap().clone();
                    panic!(
                        "wado serve exited (status {status}) after reporting port {port}. \
                         stderr:\n{captured}"
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let captured = stderr_buf.lock().unwrap().clone();
            panic!(
                "wado serve reported port {port} but did not accept connections within 60s. \
                 stderr:\n{captured}"
            );
        }
        if let Ok(Some(status)) = child.try_wait() {
            let captured = stderr_buf.lock().unwrap().clone();
            panic!("wado serve exited before listening (status {status}). stderr:\n{captured}");
        }
        if Instant::now() >= deadline {
            let captured = stderr_buf.lock().unwrap().clone();
            panic!("wado serve did not report a listening port within 60s. stderr:\n{captured}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Send `request` as it is and hand back the connection with the response
/// unread, for a caller that drives the read itself.
fn send(port: u16, request: &str, timeout: Duration) -> TcpStream {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = TcpStream::connect(&addr).expect("connect");
    stream.set_read_timeout(Some(timeout)).unwrap();
    stream.set_write_timeout(Some(timeout)).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    stream
}

/// Send a minimal HTTP/1.1 GET, the response left unread as [`send`] does.
fn send_get(port: u16, path: &str, timeout: Duration) -> TcpStream {
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    send(port, &request, timeout)
}

/// Read a response off `stream` to EOF, raw (status line, headers, blank
/// line, body — chunk framing intact).
fn read_response(mut stream: TcpStream) -> String {
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

/// Send a minimal HTTP/1.1 GET and return the full raw response text.
fn http_get_raw(port: u16, path: &str, timeout: Duration) -> String {
    read_response(send_get(port, path, timeout))
}

/// Parse `(status_code, body)` from a raw HTTP/1.1 response, a chunked body
/// decoded so a test compares what the service wrote rather than its framing.
fn parse_response(response: &str) -> (u16, String) {
    let status_line = response
        .lines()
        .next()
        .expect("status line in HTTP response");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("could not parse status from: {status_line}"));

    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((response, ""));
    let chunked = head.to_lowercase().contains("transfer-encoding: chunked");
    let body = if chunked {
        decode_chunked(body)
    } else {
        body.to_string()
    };
    (status, body)
}

/// The payload of a chunked body: each `<hex size>\r\n<data>\r\n` up to the
/// zero-sized chunk. A body cut short (a test that hangs up mid-stream)
/// yields what arrived.
fn decode_chunked(mut wire: &str) -> String {
    let mut payload = String::new();
    while let Some((size_line, rest)) = wire.split_once("\r\n") {
        let size_hex = size_line
            .split_once(';')
            .map_or(size_line, |(size, _)| size);
        let size = usize::from_str_radix(size_hex.trim(), 16)
            .unwrap_or_else(|_| panic!("bad chunk size line: {size_line:?}"));
        if size == 0 {
            break;
        }
        let end = size.min(rest.len());
        payload.push_str(&rest[..end]);
        wire = rest[end..].trim_prefix("\r\n");
    }
    payload
}

fn http_get(port: u16, path: &str, timeout: Duration) -> (u16, String) {
    parse_response(&http_get_raw(port, path, timeout))
}

/// Wait for the server's first `fuel N <what>` line, and split it.
fn await_fuel_line(stderr: &Mutex<String>, within: Duration) -> (u64, String) {
    let deadline = Instant::now() + within;
    loop {
        let captured = stderr.lock().unwrap().clone();
        if let Some(line) = captured.lines().find_map(|l| l.strip_prefix("fuel ")) {
            let (fuel, what) = line.split_once(' ').unwrap();
            return (fuel.parse().unwrap(), what.to_owned());
        }
        assert!(
            Instant::now() < deadline,
            "no fuel line; stderr:\n{captured}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Each request reports the fuel its handler spent, once the handler is done.
/// The query stays out of the log, since it can carry credentials.
#[test]
fn report_fuel_logs_each_request() {
    let (_guard, port, stderr) = start_serve("serve_hello.wado", &["--report-fuel"]);
    let (status, _body) = http_get(port, "/hello?token=secret", Duration::from_secs(10));
    assert_eq!(status, 200);

    let (fuel, what) = await_fuel_line(&stderr, Duration::from_secs(10));
    assert!(fuel > 0);
    assert_eq!(what, "GET /hello");
}

/// A request that traps its worker still reports what it spent.
#[test]
fn report_fuel_logs_a_request_that_traps() {
    let (_guard, port, stderr) =
        start_serve("serve_hang.wado", &["--timeout", "1", "--report-fuel"]);
    let (status, _body) = http_get(port, "/", Duration::from_mins(1));
    assert_eq!(status, 504);

    let (fuel, what) = await_fuel_line(&stderr, Duration::from_mins(1));
    assert!(fuel > 0);
    assert_eq!(what, "GET / (trapped)");
}

/// A service has a program name, as `wado run` would give it, and no arguments.
#[test]
fn a_service_has_a_program_name() {
    let (_guard, port, _stderr) = start_serve("serve_args.wado", &[]);
    let (status, body) = http_get(port, "/", Duration::from_secs(10));
    assert_eq!(status, 200);
    let program = fixture_path("serve_args.wado");
    let expected = format!("Option::Some({:?}) []", program.to_string_lossy());
    assert_eq!(body, expected);
}

/// wasmtime keeps `Host` from the guest's headers, so the authority is the only
/// place a service can read it.
#[test]
fn a_service_sees_the_authority_the_client_asked_for() {
    let (_guard, port, _stderr) = start_serve("serve_target.wado", &[]);
    let ask = |request: &str| {
        let request = format!("{request}Connection: close\r\n\r\n");
        parse_response(&read_response(send(
            port,
            &request,
            Duration::from_secs(10),
        )))
    };
    let target =
        r#"Option::Some(Scheme::Http) Option::Some("a.example:81") Option::Some("/p?q=1")"#;

    let origin_form = ask("GET /p?q=1 HTTP/1.1\r\nHost: a.example:81\r\n");
    assert_eq!(origin_form, (200, target.to_owned()));
    // The target's own authority wins over `Host` (RFC 9112, section 3.2.2).
    let absolute_form = ask("GET http://a.example:81/p?q=1 HTTP/1.1\r\nHost: b.example\r\n");
    assert_eq!(absolute_form, (200, target.to_owned()));

    // RFC 9112, section 3.2, answers each of these with a 400.
    for hosts in [
        "",
        "Host: a\r\nHost: b\r\n",
        "Host: a b\r\n",
        "Host: a@b\r\n",
    ] {
        let (status, body) = ask(&format!("GET / HTTP/1.1\r\n{hosts}"));
        assert_eq!(status, 400, "{hosts:?}: {body}");
    }
}

/// WASI HTTP has no field for the client's address, so a service reads it here.
/// The server vouches for the last address alone; the rest is the client's word.
#[test]
fn a_service_sees_the_address_a_request_came_from() {
    let (_guard, port, _stderr) = start_serve("serve_forwarded_for.wado", &[]);
    let ask = |headers: &str| {
        let request = format!("GET / HTTP/1.1\r\nHost: a\r\n{headers}Connection: close\r\n\r\n");
        parse_response(&read_response(send(
            port,
            &request,
            Duration::from_secs(10),
        )))
    };

    assert_eq!(ask(""), (200, "127.0.0.1".to_owned()));
    assert_eq!(
        ask("X-Forwarded-For: 192.0.2.7\r\nX-Forwarded-For: 192.0.2.8, 192.0.2.9\r\n"),
        (200, "192.0.2.7, 192.0.2.8, 192.0.2.9, 127.0.0.1".to_owned())
    );
}

/// A service reaches the host network, as a `wado run` program does.
#[test]
fn a_service_may_use_sockets() {
    let (_guard, port, _stderr) = start_serve("serve_network.wado", &[]);
    let (status, body) = http_get(port, "/", Duration::from_secs(10));
    assert_eq!(status, 200);
    assert_eq!(body, "tcp bound, udp bound, localhost resolved");
}

#[test]
fn a_service_starts_as_many_workers_as_run_in_parallel() {
    let (_guard, port, _stderr) = start_serve("serve_worker_limit.wado", &[]);
    let (status, body) = http_get(port, "/", Duration::from_secs(30));
    assert_eq!(status, 200);
    assert_eq!(body, "exhausted 42");
}

/// The compiler lowers `ErrorContext` to the Component Model's error-context
/// builtins, which wasmtime refuses to load unless that feature is enabled.
#[test]
fn a_service_may_use_error_context() {
    let (_guard, port, _stderr) = start_serve("serve_error_context.wado", &[]);
    let (status, _body) = http_get(port, "/", Duration::from_secs(10));
    assert_eq!(status, 200);
}

/// A guest stuck in pure wasm past `--timeout` should trap (via
/// `set_epoch_deadline`) and the client should see a 504 — not a connection
/// drop, not a 500, not a hang.
#[test]
fn timeout_returns_504_for_runaway_guest() {
    let (_guard, port, _stderr) = start_serve("serve_hang.wado", &["--timeout", "2"]);

    let start = Instant::now();
    // The client read timeout must be a generous *upper bound on the worst
    // case CI run*, not the test's actual deadline — that lives in the
    // `elapsed` assertions below. A tight client timeout panics on
    // `read_to_string` as `WouldBlock` whenever CI is slower than the
    // assertion would have allowed, hiding the useful "elapsed was Xs"
    // signal behind an opaque socket-level error.
    let (status, body) = http_get(port, "/", Duration::from_mins(1));
    let elapsed = start.elapsed();

    assert_eq!(status, 504, "expected 504 Gateway Timeout; body: {body:?}");
    assert!(
        body.contains("timed out"),
        "504 body should mention the timeout; got: {body:?}",
    );
    // The 504 reaches the client via one of two paths, and which one wins
    // depends on how CPU-starved the host is:
    //   * graceful: the first-byte timeout in `dispatch_request` fires at
    //     ~`--timeout` (2s) — this needs a free tokio worker thread;
    //   * backstop: when a runaway guest monopolises every tokio worker
    //     thread (e.g. a single-core CI runner), the first-byte timeout is
    //     itself starved, so the 504 only resolves once the epoch deadline
    //     (`--timeout` + 5s grace) traps the guest and frees the runtime.
    // So the legitimate window is wide. The lower bound proves the timeout
    // is actually enforced (CPU starvation only ever *delays* the 504, so
    // it cannot make this bound flaky); the upper bound is generous enough
    // that only a genuine "timeout never fires" regression — which would
    // instead hit the 1-minute client read timeout — trips it.
    assert!(
        elapsed >= Duration::from_millis(1500),
        "504 returned in {elapsed:?} — earlier than the configured 2s timeout, \
         which suggests the timeout isn't actually being enforced",
    );
    assert!(
        elapsed <= Duration::from_secs(20),
        "504 returned in {elapsed:?} — far later than the 2s timeout or its \
         epoch-deadline backstop, which suggests the timeout isn't enforced",
    );
}

/// The response body should leave the server one frame at a time rather
/// than being buffered into a single `Content-Length` blob. We verify
/// this end-to-end by asserting the response uses HTTP/1.1 chunked
/// transfer encoding (the only way hyper can deliver a body whose total
/// length isn't known up front), and that the literal body bytes survive
/// the trip through the streaming pipeline.
#[test]
fn responds_with_streamed_chunked_body() {
    let (_guard, port, _stderr) = start_serve("serve_hello.wado", &[]);

    let raw = http_get_raw(port, "/", Duration::from_secs(15));
    let (status, body) = parse_response(&raw);

    assert_eq!(status, 200, "expected 200 OK; got raw response:\n{raw}");
    let header_block = raw
        .split_once("\r\n\r\n")
        .map(|(h, _)| h.to_lowercase())
        .unwrap_or_default();
    assert!(
        header_block.contains("transfer-encoding: chunked"),
        "expected chunked transfer encoding (proof the streaming path is wired); \
         got headers:\n{header_block}",
    );
    assert!(
        !header_block.contains("content-length:"),
        "streaming responses should not advertise a Content-Length; got headers:\n{header_block}",
    );
    assert!(
        body.contains("Hello"),
        "expected 'Hello' to survive the streaming pipeline; got chunked body:\n{body}",
    );
}

/// Issue #1138: a client that reads the response head but then stops
/// draining the body — while keeping the connection open — must not pin
/// the worker's fiber stack forever. The body pump applies a per-frame
/// idle timeout (`--timeout`); once a `frame_tx.send` stalls past it the
/// pump aborts and logs. We assert that abort happens.
#[test]
fn non_draining_client_does_not_pin_worker_stack() {
    let (_guard, port, stderr) = start_serve("serve_big_body.wado", &["--timeout", "2"]);

    // Read just the head plus a little body, then stall: stop reading
    // while holding the socket open.
    let mut stream = send_get(port, "/", Duration::from_secs(5));

    // Drain a small fixed amount so the response head has definitely been
    // produced, then never read again.
    let mut head = [0u8; 8192];
    let n = stream.read(&mut head).expect("read response head");
    assert!(n > 0, "expected some response bytes before stalling");

    // The connection stays open (`stream` is still in scope) but is no
    // longer drained. Within `--timeout` plus slack the body pump should
    // give up and log the abort. Without the idle timeout it blocks on
    // `frame_tx.send` forever and this loop times out.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if stderr.lock().unwrap().contains("Request body pump aborted") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "body pump did not abort within 30s for a non-draining client; \
             stderr:\n{}",
            stderr.lock().unwrap(),
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // Hold the connection until the abort is observed so it is attributed
    // to the stall, not to a client disconnect (which is a separate path).
    drop(stream);
}

/// `--max-concurrency` sizes the fiber-stack pool, so it has to *bound*
/// in-flight requests too: a worker that spawned every arriving request
/// would ask the pooling allocator for more stacks than it reserved and
/// fail the excess requests. Eight clients against a two-deep server must
/// all be served — the surplus waits its turn instead of erroring.
#[test]
fn max_concurrency_bounds_in_flight_requests() {
    let (_guard, port, stderr) = start_serve(
        "serve_waiting_handler.wado",
        &["--workers", "1", "--max-concurrency", "2"],
    );

    let clients: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(move || http_get(port, "/slow", Duration::from_mins(1))))
        .collect();

    for client in clients {
        let (status, body) = client.join().expect("client thread panicked");
        assert_eq!(
            status,
            200,
            "every request must be served once the surplus waits for a slot; \
             body: {body:?}, stderr:\n{}",
            stderr.lock().unwrap(),
        );
        assert!(
            body.contains("served"),
            "expected the handler's body; got: {body:?}",
        );
    }
}

/// Each in-flight handler holds a fiber on its worker's store, so a store must
/// admit as many as `--max-concurrency` lets in. wasmtime caps live fibers per
/// store at 64 by default, and reaching that cap traps the store, failing every
/// request on it.
#[test]
fn a_worker_admits_more_than_64_handlers_in_flight() {
    let (_guard, port, stderr) = start_serve(
        "serve_waiting_handler.wado",
        &["--workers", "1", "--max-concurrency", "100"],
    );

    let clients: Vec<_> = (0..100)
        .map(|_| std::thread::spawn(move || http_get(port, "/slow", Duration::from_mins(1))))
        .collect();

    for client in clients {
        let (status, body) = client.join().expect("client thread panicked");
        assert_eq!(
            status,
            200,
            "body: {body:?}, stderr:\n{}",
            stderr.lock().unwrap(),
        );
    }
}

/// A request that waits for a worker slot is still waiting for its first
/// byte, so `--timeout` has to cover that wait too. With a one-deep worker
/// held by a handler parked in a host call, the requests behind it queue —
/// and must each get a 504 rather than hang with no response at all.
#[test]
fn queued_request_times_out_instead_of_hanging() {
    let (_guard, port, stderr) = start_serve(
        "serve_waiting_handler.wado",
        &["--workers", "1", "--max-concurrency", "1", "--timeout", "2"],
    );

    // The first takes the worker's only in-flight slot; the second sits in
    // the queue; the third cannot even be queued.
    let start = Instant::now();
    let sent: Vec<TcpStream> = (1..=3)
        .map(|_| send_get(port, "/park", Duration::from_mins(1)))
        .collect();
    for (nth, stream) in (1..).zip(sent) {
        let (status, body) = parse_response(&read_response(stream));
        assert_eq!(
            status,
            504,
            "request {nth} must time out, not hang; body: {body:?}, stderr:\n{}",
            stderr.lock().unwrap(),
        );
    }
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "the wait for a worker slot is escaping --timeout",
    );
}

/// A 504 must also hand the worker its in-flight slot back. Once the timeout
/// has fired nobody is waiting for that handler, so a guest still parked in a
/// host call is work with no consumer: keeping it costs the worker a slot for
/// good, and `--max-concurrency` of them would wedge it for the life of the
/// process — the epoch deadline cannot reclaim a guest that runs no wasm.
#[test]
fn a_timed_out_handler_releases_its_worker_slot() {
    let (_guard, port, stderr) = start_serve(
        "serve_waiting_handler.wado",
        &["--workers", "1", "--max-concurrency", "1", "--timeout", "2"],
    );

    let (status, body) = http_get(port, "/park", Duration::from_mins(1));
    assert_eq!(status, 504, "expected the park to time out; body: {body:?}");

    let (status, body) = http_get(port, "/", Duration::from_mins(1));
    assert_eq!(
        status,
        200,
        "the worker never got its only slot back; body: {body:?}, stderr:\n{}",
        stderr.lock().unwrap(),
    );
    assert!(
        body.contains("served"),
        "expected the handler's body; got: {body:?}",
    );
}

/// The host hands hyper the first body frame together with the head when
/// the guest has already produced one. A guest that returns its head and
/// writes its body much later must still see the head go out at once.
#[test]
fn response_head_is_not_held_for_a_slow_body() {
    let (_guard, port, _stderr) = start_serve("serve_delayed_body.wado", &[]);

    let start = Instant::now();
    let mut stream = send_get(port, "/", Duration::from_mins(1));

    // The fixture delays its first body byte by 3s. Reading anything at all
    // therefore proves the head was not held for it.
    let mut head = [0u8; 1024];
    let n = stream.read(&mut head).expect("read response head");
    let head_elapsed = start.elapsed();
    let head = String::from_utf8_lossy(&head[..n]).to_string();

    assert!(
        head.starts_with("HTTP/1.1 200"),
        "expected the status line in the first read; got: {head:?}",
    );
    assert!(
        head_elapsed < Duration::from_secs(2),
        "the head arrived in {head_elapsed:?}, i.e. behind the fixture's 3s body \
         delay — the head is being held for the first body frame",
    );

    let mut rest = String::new();
    stream.read_to_string(&mut rest).expect("read body");
    assert!(
        rest.contains("late"),
        "expected the delayed body to follow the head; got: {rest:?}",
    );
}

/// A worker due to be recycled goes on answering while a response it began still
/// streams, such as a long-lived event stream.
#[test]
fn a_recycled_worker_serves_beside_a_streaming_response() {
    let (_guard, port, stderr) = start_serve(
        "serve_delayed_body.wado",
        &["--workers", "1", "--recycle-requests", "1"],
    );

    let start = Instant::now();
    let mut streams = Vec::new();
    for nth in 1..=3 {
        let mut stream = send_get(port, "/", Duration::from_mins(1));
        let mut head = [0u8; 1024];
        let n = stream.read(&mut head).expect("read response head");
        assert!(
            head[..n].starts_with(b"HTTP/1.1 200") && start.elapsed() < Duration::from_secs(2),
            "request {nth} waited {:?} for the first one's 3s body; stderr:\n{}",
            start.elapsed(),
            stderr.lock().unwrap(),
        );
        streams.push(stream);
    }
    for mut stream in streams {
        let mut rest = String::new();
        stream.read_to_string(&mut rest).expect("read body");
        assert!(
            rest.contains("late"),
            "a recycled worker finishes its responses; got: {rest:?}"
        );
    }
}

/// SIGTERM should trigger the shutdown path: the accept loop stops, the
/// drain phase runs, and the process exits with status 0. Verifies both
/// the exit status and the operator-facing log line so a regression that
/// merely SIGKILLs the child (skipping drain) would fail this test.
#[test]
fn sigterm_triggers_graceful_shutdown() {
    let (mut guard, _port, stderr) = start_serve("serve_hello.wado", &[]);

    let pid = guard.pid();
    // SAFETY: pid was just observed for our owned child; the worst case
    // from a stale pid would be ESRCH, which we ignore.
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    assert_eq!(
        rc,
        0,
        "kill(SIGTERM) failed: errno={}",
        std::io::Error::last_os_error()
    );

    // Without an in-flight request the drain phase is essentially a no-op,
    // so 15s is far more than the shutdown should ever need.
    let deadline = Instant::now() + Duration::from_secs(15);
    let exit = loop {
        match guard.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                assert!(
                    Instant::now() < deadline,
                    "server did not exit within 15s after SIGTERM"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("try_wait failed: {e}"),
        }
    };

    assert!(
        exit.success(),
        "graceful shutdown should exit with status 0; got {exit:?}",
    );
    let captured = stderr.lock().unwrap().clone();
    assert!(
        captured.contains("Shutdown signal received"),
        "expected the shutdown log line in stderr; got:\n{captured}",
    );
}
