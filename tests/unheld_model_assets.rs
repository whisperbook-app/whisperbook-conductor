//! 1.4.8: a pinned model file the phone does not hold is accepted on its pin
//! (conductor.unheld_model_assets.v1).
use serde_json::json;
use whisperbook_conductor::protocol;

#[test]
fn describe_lists_the_unheld_model_assets_feature() {
    assert_eq!(
        protocol::UNHELD_MODEL_ASSETS_FEATURE,
        "conductor.unheld_model_assets.v1"
    );
    let capabilities = protocol::describe();
    let features = |id: &str| {
        capabilities["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["operation_id"] == id)
            .unwrap()["features"]
            .as_array()
            .unwrap()
            .contains(&json!("conductor.unheld_model_assets.v1"))
    };
    assert!(features("conductor.plan"));
    assert!(!features("conductor.plan_window"));
}
