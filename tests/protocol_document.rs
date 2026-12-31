//! The document of the protocol is enough to write a client, so it must be true.

use browser_transport::Code;
use browser_transport::frame::{Frame, Limits, name_in_path};

const DOCUMENT: &str = include_str!("../docs/protocol.md");

#[test]
fn l2_the_byte_examples_in_the_protocol_document_are_true() {
    let block = DOCUMENT.split("```bytes\n").nth(1).unwrap();
    let block = block.split("```").next().unwrap();
    let eight = [1, 2, 3, 4, 5, 6, 7, 8];
    let frames = [
        Frame::Limits(Limits {
            largest_datagram: 1162,
            largest_packet: 1400,
            largest_message: 65_507,
            idle_seconds: 120,
        }),
        Frame::Packet("hi".into()),
        Frame::Packet("".into()),
        Frame::Message("gg".into()),
        Frame::Ping(eight),
        Frame::Pong(eight, 40_000),
        Frame::Close(Code::FULL, "full".into()),
        Frame::Alive,
    ];
    let lines: Vec<&str> = block.lines().collect();
    assert_eq!(lines.len(), frames.len());
    for (line, frame) in lines.iter().zip(frames) {
        let (_, hex) = line.rsplit_once("   ").unwrap();
        let bytes: Vec<u8> = hex
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();
        assert_eq!(frame.encode(), bytes, "{line}");
        assert_eq!(Frame::decode(bytes.into()), Ok(frame), "{line}");
    }
    let message = Frame::Message("gg".into()).encode_with_length();
    let hex: Vec<String> = message.iter().map(|byte| format!("{byte:02x}")).collect();
    assert!(DOCUMENT.contains(&format!("`{}`", hex.join(" "))));
}

#[test]
fn b1_the_codes_in_the_document_the_library_and_the_client_agree() {
    let client = include_str!("../client/browser-transport.js");
    let types = include_str!("../client/browser-transport.d.ts");
    for (code, name) in [
        (Code::DONE, "done"),
        (Code::STOPPING, "stopping"),
        (Code::IDLE, "idle"),
        (Code::SERVER_GONE, "server_gone"),
        (Code::FULL, "full"),
        (Code::TOO_MANY, "too_many"),
        (Code::TOO_FAST, "too_fast"),
        (Code::PROTOCOL, "protocol"),
        (Code::UNKNOWN_SERVER, "unknown_server"),
        (Code::VERSION, "version"),
    ] {
        let (number, upper) = (code.0, name.to_uppercase());
        assert!(
            DOCUMENT.contains(&format!("| {number} | {name} |")),
            "{name}"
        );
        assert!(client.contains(&format!("{upper}: {number}")), "{name}");
        assert!(types.contains(&format!("{upper}: {number}")), "{name}");
    }
}

#[test]
fn l2_content_that_is_too_short_or_unknown_or_longer_is_handled_as_written() {
    for short in [&[][..], &[0, 1, 2], &[3, 1], &[4], &[5, 1]] {
        assert!(Frame::decode(short.to_vec().into()).is_err(), "{short:?}");
    }
    assert_eq!(Frame::decode(vec![9, 1].into()), Ok(Frame::Unknown(9)));
    let longer = vec![3, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let ping = Frame::Ping([1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(Frame::decode(longer.into()), Ok(ping));
}

#[test]
fn g2_a_path_holds_a_name_and_nothing_else() {
    assert_eq!(name_in_path("/bt1/zone"), Some("zone"));
    assert_eq!(name_in_path("/bt1/a-b_9"), Some("a-b_9"));
    let long = format!("/bt1/{}", "a".repeat(65));
    for wrong in [
        "/bt1/",
        "/bt1",
        "/",
        "",
        "/bt2/zone",
        "/bt1/zone/",
        "/bt1/Zone",
        "/bt1/zone?x=1",
        "/bt1/127.0.0.1:5000",
        "/bt1/zo%6ee",
        "/bt1/../zone",
        &long,
    ] {
        assert_eq!(name_in_path(wrong), None, "{wrong}");
    }
}
