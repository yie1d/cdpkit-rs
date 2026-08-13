const SUPPORT: &str = include_str!("../examples/support/mod.rs");
const BASIC: &str = include_str!("../examples/basic.rs");
const DOM: &str = include_str!("../examples/dom.rs");
const EVALUATE: &str = include_str!("../examples/evaluate.rs");
const EVENTS: &str = include_str!("../examples/events.rs");
const NETWORK: &str = include_str!("../examples/network.rs");
const SCREENSHOT: &str = include_str!("../examples/screenshot.rs");
const README: &str = include_str!("../examples/README.md");

fn raw_arm_deserializes(
    source: &str,
    method: &str,
    next_arm: &str,
    event_type: &str,
) -> Result<(), String> {
    let arm_start = format!("\"{method}\" => {{");
    let start = source
        .find(&arm_start)
        .ok_or_else(|| format!("missing match arm {method}"))?;
    let arm = &source[start..];
    let end = arm
        .find(next_arm)
        .ok_or_else(|| format!("missing end boundary for {method}"))?;
    let arm = &arm[..end];

    if !arm.contains(event_type) {
        return Err(format!("{method} does not deserialize as {event_type}"));
    }
    if !arm.contains("serde_json::from_value((*event.params).clone())?;") {
        return Err(format!("{method} does not deserialize its own raw params"));
    }
    Ok(())
}

#[test]
fn examples_share_connection_and_checked_navigation_helpers() {
    assert!(SUPPORT.contains("pub async fn connect()"));
    assert!(SUPPORT.contains("CDP_WS_URL"));
    assert!(SUPPORT.contains("fn connection_env("));
    assert!(SUPPORT.contains("value.trim()"));
    assert!(SUPPORT.contains("format!(\"{name} must not be empty\")"));
    assert!(SUPPORT.contains("format!(\"{name} is not valid Unicode\")"));
    for variable in ["CDP_WS_URL", "CDP_HOST"] {
        assert!(
            SUPPORT.contains(&format!(
                "connection_env(\"{variable}\", std::env::var(\"{variable}\"))"
            )),
            "{variable} must use the validated environment-variable path"
        );
    }
    assert!(SUPPORT.contains("pub async fn navigate("));
    assert!(SUPPORT.contains("response.error_text"));

    for (name, example, expected_navigations) in [
        ("basic", BASIC, 1),
        ("dom", DOM, 1),
        ("evaluate", EVALUATE, 1),
        ("events", EVENTS, 2),
        ("network", NETWORK, 1),
        ("screenshot", SCREENSHOT, 1),
    ] {
        assert!(example.contains("support::connect().await?"));
        assert_eq!(
            example.matches("support::navigate(").count(),
            expected_navigations,
            "{name} must route every navigation through support::navigate"
        );
        assert!(
            !example.contains("page::methods::Navigate::new"),
            "{name} bypasses checked navigation"
        );
    }
}

#[test]
fn network_demonstrates_one_ordered_raw_event_stream() {
    assert_eq!(NETWORK.matches(".observe(").count(), 1);
    for method in [
        "Network.requestWillBeSent",
        "Network.responseReceived",
        "Page.loadEventFired",
    ] {
        assert!(NETWORK.contains(method), "missing raw pattern {method}");
    }

    let observe = NETWORK.find(".observe(").unwrap();
    let page_enable = NETWORK.find("page::methods::Enable").unwrap();
    let network_enable = NETWORK.find("network::methods::Enable").unwrap();
    let navigate = NETWORK.find("support::navigate(").unwrap();
    assert!(observe < page_enable && observe < network_enable);
    assert!(page_enable < navigate && network_enable < navigate);

    for (method, next_arm, event_type) in [
        (
            "Network.requestWillBeSent",
            "\"Network.responseReceived\" => {",
            "network::events::RequestWillBeSent",
        ),
        (
            "Network.responseReceived",
            "\"Page.loadEventFired\" => {",
            "network::events::ResponseReceived",
        ),
        (
            "Page.loadEventFired",
            "method => unreachable!",
            "page::events::LoadEventFired",
        ),
    ] {
        raw_arm_deserializes(NETWORK, method, next_arm, event_type).unwrap();
    }
    assert!(NETWORK.contains("[Request #{} before page load]"));
    assert!(NETWORK.contains("[Response #{} before page load]"));
    assert!(NETWORK.contains("Requests observed before page load"));
    assert!(NETWORK.contains("Responses observed before page load"));
    let load_branch = NETWORK.find("\"Page.loadEventFired\" =>").unwrap();
    let stop = NETWORK[load_branch..].find("break Ok").unwrap();
    assert!(NETWORK[load_branch..load_branch + stop].contains("observed before page load"));
    assert!(!NETWORK.contains("::subscribe"));
    assert!(!NETWORK.contains("Total requests"));
    assert!(!NETWORK.contains("Total responses"));
}

#[test]
fn raw_event_contract_rejects_a_deserializer_found_only_in_a_later_arm() {
    let counterfactual = r#"
        "Network.requestWillBeSent" => {
            let event: network::events::RequestWillBeSent = missing_deserializer;
        }
        "Network.responseReceived" => {
            let event: network::events::ResponseReceived =
                serde_json::from_value((*event.params).clone())?;
        }
    "#;

    let result = raw_arm_deserializes(
        counterfactual,
        "Network.requestWillBeSent",
        "\"Network.responseReceived\" => {",
        "network::events::RequestWillBeSent",
    );
    assert_eq!(
        result.unwrap_err(),
        "Network.requestWillBeSent does not deserialize its own raw params"
    );
}

#[test]
fn readme_scopes_cleanup_to_the_created_target_lifecycle() {
    assert!(README.contains("After target creation succeeds"));
    assert!(README.contains(
        "If target creation fails after the connection succeeds, dropping the CDP handle closes the connection automatically"
    ));
    assert!(README.contains("If the connection itself fails, no handle exists"));
    assert!(!README.contains("then always requests `CDP::close()`"));
}

#[test]
fn examples_avoid_unnecessary_readiness_workarounds() {
    assert!(!EVALUATE.contains("runtime::methods::Enable"));
    assert!(!SCREENSHOT.contains("tokio::time::sleep"));
    assert!(!DOM.contains("DOM manipulation"));
}
