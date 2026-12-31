//! Every requirement has a test with its number in its name.

const TESTS: [&str; 19] = [
    include_str!("browser/browser.test.mjs"),
    include_str!("browser.rs"),
    include_str!("gateway.rs"),
    include_str!("hostile.rs"),
    include_str!("library.rs"),
    include_str!("measure.rs"),
    include_str!("network.rs"),
    include_str!("protocol_document.rs"),
    include_str!("../src/door.rs"),
    include_str!("../src/http3.rs"),
    include_str!("../src/listener.rs"),
    include_str!("../src/origin.rs"),
    include_str!("../src/queue.rs"),
    include_str!("../src/session.rs"),
    include_str!("../src/websocket.rs"),
    include_str!("../src/gateway/admission.rs"),
    include_str!("../src/gateway/bridge.rs"),
    include_str!("../src/gateway/http.rs"),
    include_str!("../src/gateway/settings.rs"),
];

#[test]
fn every_requirement_has_a_test_with_its_number() {
    let numbers: Vec<String> = include_str!("../docs/requirements.md")
        .lines()
        .filter_map(|line| line.strip_prefix("- **")?.split_once("**"))
        .map(|(number, _)| number.to_lowercase())
        .filter(|number| number.bytes().any(|byte| byte.is_ascii_digit()))
        .collect();
    assert_eq!(numbers.len(), 27, "{numbers:?}");
    let names: Vec<&str> = TESTS
        .iter()
        .flat_map(|file| file.lines())
        .filter_map(|line| {
            let line = line.trim_start();
            let name = ["fn ", "async fn ", "test(\"", "test(`"]
                .iter()
                .find_map(|start| line.strip_prefix(start))?;
            name.split(['(', '"', '`']).next()
        })
        .collect();
    for number in numbers {
        let first = format!("{number}_");
        let later = format!("_{number}_");
        let found = names
            .iter()
            .any(|name| name.starts_with(&first) || name.contains(&later));
        assert!(found, "nothing tests {number}");
    }
}
