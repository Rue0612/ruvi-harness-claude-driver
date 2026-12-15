use std::io::Cursor;

use super::*;

#[test]
fn decodes_requests_notifications_and_responses() {
    let request = decode(r#"{"jsonrpc":"2.0","id":1,"method":"driver/initialize"}"#).unwrap();
    assert_eq!(
        request,
        Incoming::Request {
            id: json!(1),
            method: "driver/initialize".into(),
            params: Value::Null
        }
    );
    let note =
        decode(r#"{"jsonrpc":"2.0","method":"driver/cancel","params":{"sessionId":"s"}}"#).unwrap();
    assert_eq!(
        note,
        Incoming::Notification {
            method: "driver/cancel".into(),
            params: json!({"sessionId": "s"})
        }
    );
    let answer = decode(r#"{"jsonrpc":"2.0","id":"driver-1","error":{"code":-32601}}"#).unwrap();
    assert_eq!(
        answer,
        Incoming::Response {
            id: json!("driver-1"),
            outcome: Err(json!({"code": -32601}))
        }
    );
}

/// Batches are refused, as the daemon's transport refuses them.
#[test]
fn refuses_batches_and_garbage() {
    assert!(matches!(decode("[]"), Err(DecodeError::Invalid(_))));
    assert!(matches!(decode("{"), Err(DecodeError::Parse(_))));
    assert!(matches!(
        decode(r#"{"id":1}"#),
        Err(DecodeError::Invalid(_))
    ));
}

/// A line over the limit is skipped whole, and the next line still reads.
#[test]
fn skips_lines_over_the_limit() {
    let mut input = Cursor::new(b"0123456789\nok\nlastline".to_vec());
    assert_eq!(read_line(&mut input, 4).unwrap(), Line::TooLarge);
    assert_eq!(read_line(&mut input, 4).unwrap(), Line::Text("ok".into()));
    assert_eq!(read_line(&mut input, 4).unwrap(), Line::TooLarge);
    assert_eq!(read_line(&mut input, 4).unwrap(), Line::Eof);
}

#[test]
fn reads_a_final_line_without_newline() {
    let mut input = Cursor::new(b"abc".to_vec());
    assert_eq!(read_line(&mut input, 8).unwrap(), Line::Text("abc".into()));
    assert_eq!(read_line(&mut input, 8).unwrap(), Line::Eof);
}

#[test]
fn outbox_writes_one_json_value_per_line() {
    let mut outbox = Outbox::new(Vec::new());
    let id = outbox
        .request("driver/request_permission", &json!({}))
        .unwrap();
    outbox.respond(&json!(7), &json!({"ok": true})).unwrap();
    let text = String::from_utf8(outbox.into_inner()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["id"], id);
    assert_eq!(
        lines[1],
        json!({"jsonrpc": "2.0", "id": 7, "result": {"ok": true}})
    );
}
