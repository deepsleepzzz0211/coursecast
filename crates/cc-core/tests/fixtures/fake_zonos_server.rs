//! Standalone fake `zonos3-server` fixture compiled by the lifecycle tests with rustc.
//!
//! It accepts the same CLI flags the real server receives (`<backbone> --zac ... ...
//! --host 127.0.0.1 --port N --cpu`), implements `GET /v2/health` and
//! `POST /v2/generate`, and records its pid/args to `CC_FAKE_ZONOS_LOG` so tests can
//! verify arguments and reap behaviour. `CC_FAKE_ZONOS_MODE` selects failure modes:
//! `ok`, `exit`, `bindfail`, `nohealth`, `genfail`.

use std::env;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process;
use std::thread;
use std::time::Duration;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    log_start(&args);

    if let Some(ms) = env::var("CC_FAKE_ZONOS_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        thread::sleep(Duration::from_millis(ms));
    }

    let mode = env::var("CC_FAKE_ZONOS_MODE").unwrap_or_else(|_| "ok".to_string());
    if mode == "exit" {
        process::exit(7);
    }
    if mode == "bindfail" {
        let busy: u16 = env::var("CC_FAKE_ZONOS_BUSY_PORT")
            .expect("bindfail mode requires CC_FAKE_ZONOS_BUSY_PORT")
            .parse()
            .expect("busy port must be a number");
        if TcpListener::bind(("127.0.0.1", busy)).is_ok() {
            process::exit(4);
        }
        process::exit(2);
    }

    let host = arg_value(&args, "--host").unwrap_or_else(|| "127.0.0.1".to_string());
    let port: u16 = arg_value(&args, "--port")
        .and_then(|v| v.parse().ok())
        .expect("missing --port");
    let listener = match TcpListener::bind((host.as_str(), port)) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("fake zonos3-server bind failed: {err}");
            process::exit(3);
        }
    };

    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            break;
        };
        handle_connection(stream, &mode);
    }
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].clone())
}

fn log_start(args: &[String]) {
    let Some(path) = env::var_os("CC_FAKE_ZONOS_LOG") else {
        return;
    };
    let mut text = format!("pid {}\n", process::id());
    for arg in args {
        text.push_str(&format!("arg {arg}\n"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(text.as_bytes());
    }
}

fn handle_connection(mut stream: TcpStream, mode: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..split]);
                    let content_length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            if name.eq_ignore_ascii_case("content-length") {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + content_length {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut first = text.lines().next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("");
    let path = first.next().unwrap_or("");

    let (status, content_type, body): (u16, &str, Vec<u8>) = if method == "GET"
        && path == "/v2/health"
    {
        if mode == "nohealth" {
            (
                503,
                "application/json",
                br#"{"status":"unhealthy"}"#.to_vec(),
            )
        } else {
            (200, "application/json", br#"{"status":"ok"}"#.to_vec())
        }
    } else if method == "POST" && path == "/v2/generate" {
        if mode == "genfail" {
            (
                500,
                "application/json",
                br#"{"error":"injected generate failure"}"#.to_vec(),
            )
        } else {
            (200, "audio/wav", make_wav_44k())
        }
    } else {
        (
            404,
            "application/json",
            br#"{"error":"not found"}"#.to_vec(),
        )
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

fn make_wav_44k() -> Vec<u8> {
    let sample_rate: u32 = 44_100;
    let samples: Vec<i16> = (0..11_025)
        .map(|i| ((i as f64 * 0.08).sin() * 8_000.0) as i16)
        .collect();
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}
