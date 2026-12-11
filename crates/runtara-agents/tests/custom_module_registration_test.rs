//! Integration tests for metadata emitted by the #[capability] macro.

use runtara_agent_macro::{CapabilityInput, capability};
use serde::Deserialize;

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Custom Test Input")]
pub struct CustomTestInput {
    #[field(display_name = "Value", description = "Test value to process")]
    pub value: String,
}

#[capability(
    module = "custom_test",
    display_name = "Custom Test Action",
    description = "A test action for custom module registration"
)]
pub fn custom_test_action(input: CustomTestInput) -> Result<String, String> {
    Ok(format!("Processed: {}", input.value))
}

#[capability(
    module = "secure_custom",
    display_name = "Secure Custom Action",
    description = "A secure custom action",
    side_effects = true
)]
pub fn secure_custom_action(input: CustomTestInput) -> Result<String, String> {
    Ok(format!("Secure: {}", input.value))
}

#[test]
fn test_capability_macro_emits_metadata_statics() {
    assert_eq!(
        __CAPABILITY_META_CUSTOM_TEST_ACTION.module,
        Some("custom_test")
    );
    assert_eq!(
        __CAPABILITY_META_CUSTOM_TEST_ACTION.capability_id,
        "custom-test-action"
    );
    assert_eq!(
        __CAPABILITY_META_CUSTOM_TEST_ACTION.display_name,
        Some("Custom Test Action")
    );
    assert_eq!(__INPUT_META_CustomTestInput.fields[0].name, "value");
}

#[test]
fn test_capability_macro_emits_wasm_executor_wrapper() {
    let input = serde_json::json!({
        "value": "hello world"
    });

    let output = __executor_custom_test_action(input).expect("capability execution should succeed");

    assert_eq!(output, serde_json::json!("Processed: hello world"));
}
