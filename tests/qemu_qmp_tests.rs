use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::time::Duration;
use vm::qemu::qga::{ipv4_addresses, QgaClient};
use vm::qemu::qmp::QmpClient;

#[test]
fn qmp_handshake_skips_events_and_reports_errors() {
    let td = tempfile::tempdir().unwrap();
    let sock = td.path().join("qmp.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        writer
            .write_all(b"{\"QMP\":{\"version\":{\"qemu\":{\"major\":7}}}}\n")
            .unwrap();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let req: Value = serde_json::from_str(line.trim()).unwrap();
            match req["execute"].as_str().unwrap() {
                "qmp_capabilities" => {
                    writer.write_all(b"{\"return\":{}}\n").unwrap();
                }
                "query-status" => {
                    writer
                        .write_all(b"{\"event\":\"NOISE\",\"data\":{}}\n")
                        .unwrap();
                    writer
                        .write_all(b"{\"return\":{\"status\":\"running\"}}\n")
                        .unwrap();
                }
                "bad" => {
                    writer
                        .write_all(b"{\"error\":{\"class\":\"GenericError\",\"desc\":\"nope\"}}\n")
                        .unwrap();
                }
                _ => writer.write_all(b"{\"return\":{}}\n").unwrap(),
            }
            writer.flush().unwrap();
        }
    });

    let mut client = QmpClient::connect(&sock, Duration::from_secs(2)).unwrap();
    let status = client.command("query-status", None).unwrap();
    assert_eq!(status["status"], "running");
    let err = client.command("bad", Some(json!({ "x": 1 }))).unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");
    drop(client);
    server.join().unwrap();
}

#[test]
fn qga_sync_skips_stale_output_and_answers_commands() {
    let td = tempfile::tempdir().unwrap();
    let sock = td.path().join("qga.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let sync: Value = serde_json::from_str(line.trim()).unwrap();
        let id = sync["arguments"]["id"].as_u64().unwrap();
        writer.write_all(b"stale non-json greeting\n").unwrap();
        writer
            .write_all(format!("{{\"return\":{id}}}\n").as_bytes())
            .unwrap();
        writer.flush().unwrap();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let req: Value = serde_json::from_str(line.trim()).unwrap();
            match req["execute"].as_str().unwrap() {
                "guest-ping" => {
                    writer.write_all(b"{\"return\":{}}\n").unwrap();
                }
                "guest-network-get-interfaces" => {
                    writer
                        .write_all(
                            b"{\"return\":[{\"name\":\"lo\",\"ip-addresses\":[{\"ip-address\":\"127.0.0.1\",\"ip-address-type\":\"ipv4\"}]},{\"name\":\"eth0\",\"ip-addresses\":[{\"ip-address\":\"10.1.1.25\",\"ip-address-type\":\"ipv4\"},{\"ip-address\":\"fe80::1\",\"ip-address-type\":\"ipv6\"}]}]}\n",
                        )
                        .unwrap();
                }
                _ => writer.write_all(b"{\"return\":{}}\n").unwrap(),
            }
            writer.flush().unwrap();
        }
    });

    let mut client = QgaClient::connect(&sock, Duration::from_secs(2)).unwrap();
    assert!(client.ping());
    let ifaces = client.interfaces().unwrap();
    assert_eq!(ipv4_addresses(&ifaces), vec!["10.1.1.25".to_string()]);
    drop(client);
    server.join().unwrap();
}

#[test]
fn ipv4_extraction_filters_loopback_and_link_local() {
    let ifaces = vec![
        json!({"name": "lo", "ip-addresses": [{"ip-address": "127.0.0.1", "ip-address-type": "ipv4"}]}),
        json!({"name": "eth0", "ip-addresses": [
            {"ip-address": "169.254.1.2", "ip-address-type": "ipv4"},
            {"ip-address": "192.168.1.9", "ip-address-type": "ipv4"},
            {"ip-address": "fe80::1", "ip-address-type": "ipv6"}
        ]}),
    ];
    assert_eq!(ipv4_addresses(&ifaces), vec!["192.168.1.9".to_string()]);
}
