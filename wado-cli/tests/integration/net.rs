//! What a guest reaches under `--net`, `--no-net` and `[test] net`: a real
//! connection to a server on this machine, which no fixture can have.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::Path;
use std::thread;

use predicates::prelude::*;
use predicates::str::contains;

use crate::common::wado_in;

/// Connects to the port of 127.0.0.1 it is given in each way a guest can, and
/// prints how each went.
const PROGRAM: &str = r#"use { args, println, Environment, Stdout } from "core:cli";
use { HttpClient } from "core:http_client";
use { Client } from "wasi:http";
use {
    IpAddressFamily, IpNameLookup, IpSocketAddress, Ipv4SocketAddress, TcpSocket, UdpSocket,
} from "wasi:sockets";

fn loopback(port: u16) -> IpSocketAddress {
    return IpSocketAddress::Ipv4(Ipv4SocketAddress { port, address: [127, 0, 0, 1] });
}

export fn run() with (Client, Environment, IpNameLookup, Stdout, TcpSocket, UdpSocket) {
    let port = u16::from_str(args()[0]).unwrap();
    let client = HttpClient::new(`http://127.0.0.1:${port}`).unwrap();
    println(match client.request("/") {
        Ok(response) => `http: ${response.status}`,
        Err(e) => `http: ${e}`,
    });
    let tcp = TcpSocket::create(IpAddressFamily::Ipv4).unwrap();
    println(`tcp: ${tcp.connect(loopback(port)).wait():?}`);
    let udp = UdpSocket::create(IpAddressFamily::Ipv4).unwrap();
    println(`udp: ${udp.send(b"hi", Some(loopback(port))).wait():?}`);
    let server = TcpSocket::create(IpAddressFamily::Ipv4).unwrap();
    println(`bind: ${server.bind(loopback(0)):?}`);
    println(`lookup: ${IpNameLookup::resolve_addresses("localhost").wait() matches { Ok(_) }}`);
}
"#;

/// The port of a server that answers 204 to every connection that asks, until
/// the process ends.
fn server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            // A guest that only connects sends nothing, and closes.
            if stream.read(&mut [0; 1024]).is_ok_and(|read| read > 0) {
                stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
                    .unwrap();
            }
        }
    });
    port
}

fn run(dir: &Path, options: &[&str], port: u16) -> assert_cmd::assert::Assert {
    fs::write(dir.join("main.wado"), PROGRAM).unwrap();
    wado_in(dir)
        .arg("run")
        .args(options)
        .args(["main.wado", &port.to_string()])
        .assert()
        .success()
}

#[test]
fn a_guest_reaches_this_machine_only_where_it_is_granted() {
    let tmp = tempfile::tempdir().unwrap();
    let port = server();
    run(tmp.path(), &[], port)
        .stdout(contains("ErrorCode::HttpRequestDenied"))
        .stdout(contains("tcp: Result::Err(ErrorCode::AccessDenied)"))
        .stdout(contains("udp: Result::Err(ErrorCode::AccessDenied)"))
        .stdout(contains("bind: Result::Ok(())"))
        .stdout(contains("lookup: true"))
        .stderr(
            contains(format!(
                "error: network access refused: 127.0.0.1:{port} is not a public address\n\
                 If this program is meant to reach it, run with:\n  \
                 --net public --net 127.0.0.1:{port}\n"
            ))
            .count(1),
        );
    let _udp = UdpSocket::bind(("127.0.0.1", port)).unwrap();
    for net in ["all", &format!("127.0.0.1:{port}"), "127.0.0.0/8"] {
        run(tmp.path(), &["--net", net], port)
            .stdout(contains("http: 204"))
            .stdout(contains("tcp: Result::Ok(())"))
            .stdout(contains("udp: Result::Ok(())"))
            .stderr(contains("network access refused").not());
    }
}

#[test]
fn no_net_keeps_a_guest_off_the_network() {
    let tmp = tempfile::tempdir().unwrap();
    run(tmp.path(), &["--no-net"], server())
        .stdout(contains("tcp: Result::Err(ErrorCode::AccessDenied)"))
        .stdout(contains("udp: Result::Err(ErrorCode::AccessDenied)"))
        .stdout(contains("bind: Result::Err(ErrorCode::AccessDenied)"))
        .stdout(contains("lookup: false"))
        .stderr(contains("listening on 127.0.0.1:0 is not granted"));
}

/// A package whose test connects to `port`, and whose manifest holds `test`
/// under `[test]`.
fn package(dir: &Path, test: &str, port: u16) {
    fs::write(
        dir.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n[test]\n{test}\n"
        ),
    )
    .unwrap();
    fs::write(
        dir.join("a_test.wado"),
        format!(
            "use {{ HttpClient }} from \"core:http_client\";\n\n\
             test \"connects\" {{\n    \
             let client = HttpClient::new(\"http://localhost:{port}\").unwrap();\n    \
             assert client.request(\"/\").unwrap().status == 204;\n}}\n"
        ),
    )
    .unwrap();
}

#[test]
fn a_manifest_states_what_tests_reach() {
    let tmp = tempfile::tempdir().unwrap();
    let port = server();
    let test = |options: &[&str]| wado_in(tmp.path()).arg("test").args(options).assert();

    package(tmp.path(), "", port);
    test(&[])
        .failure()
        .stderr(contains(format!(
            "run with:\n  --net public --net localhost:{port}\n"
        )))
        .stderr(contains(format!(
            "[test]\n  net = [\"public\", \"localhost:{port}\"]"
        )));
    test(&["--net", "localhost"]).success();

    package(tmp.path(), "net = [\"localhost\"]", port);
    test(&[]).success();
    test(&["--no-net"]).failure();

    package(tmp.path(), "net = []", port);
    test(&[]).failure();

    package(tmp.path(), "net = [\"*\"]", port);
    // Whether or not the run comes to need the grant.
    for options in [&[][..], &["--no-run"], &["--net", "localhost"]] {
        test(options)
            .failure()
            .stderr(contains("invalid wado.toml: [test] net: `*` is none of"));
    }
}
