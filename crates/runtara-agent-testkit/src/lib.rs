// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Test-only agent: cheap, dependency-free capabilities that integration tests
//! and e2e scripts call to exercise agent dispatch, checkpoints, retries,
//! deadlines and cancellation.
//!
//! It keeps the capability ids and shapes the retired `utils` capabilities
//! had, so a fixture only names `testkit` instead of `utils`. It is built by
//! `scripts/build-agent-components.sh` into `target/wasm32-wasip2/release`
//! but lives outside `crates/agents`, so it is never staged into the release
//! bundle (`scripts/stage-agent-components.py`). Workflows use the language
//! for these (`wf/rand`, `wf/now`, `wf/delay`, inline arithmetic).

use rand::Rng;
use runtara_agent_macro::{CapabilityInput, capability};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Random Double Input")]
pub struct RandomDoubleInput {}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "JSON Value Input")]
pub struct ReturnInputData {
    #[field(
        display_name = "Value",
        description = "The JSON value to return as output"
    )]
    pub value: Value,
}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "String Input")]
pub struct ReturnStringInput {
    #[field(
        display_name = "Value",
        description = "The string value to return as output",
        example = "Hello World"
    )]
    pub value: String,
}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Delay Input")]
pub struct DelayInMsInput {
    #[field(
        display_name = "Delay (milliseconds)",
        description = "The amount of time to pause execution in milliseconds",
        example = "1000"
    )]
    pub delay_value: u64,
}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Calculate Expression Input")]
pub struct CalculateInput {
    #[field(
        display_name = "Expression",
        description = "Mathematical expression with variables and operators (+, -, *, /, %, parentheses)",
        example = "(x + y) * 2"
    )]
    pub expression: String,

    #[field(
        display_name = "Variables",
        description = "Map of variable names to their numeric values (supports numbers and string numbers)"
    )]
    pub variables: HashMap<String, Value>,

    #[field(
        display_name = "Enable Rounding",
        description = "Round the result to the specified number of decimal places",
        default = "false"
    )]
    #[serde(default)]
    pub enable_rounding: bool,

    #[field(
        display_name = "Decimal Places",
        description = "Number of decimal places to round to (maximum 15)",
        example = "2"
    )]
    pub decimal_places: Option<u32>,
}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Current ISO Datetime Input")]
pub struct GetCurrentIsoDatetimeInput {}

#[capability(
    module = "testkit",
    module_display_name = "Testkit",
    module_description = "Test-only capabilities for exercising agent dispatch (never shipped).",
    display_name = "Random Double",
    description = "Generate a random double between 0 and 1"
)]
pub fn random_double(_input: RandomDoubleInput) -> Result<f64, String> {
    let mut rng = rand::thread_rng();
    Ok(rng.r#gen())
}

#[capability(
    module = "testkit",
    display_name = "Return Input",
    description = "Returns the input JSON value"
)]
pub fn return_input(input: ReturnInputData) -> Result<Value, String> {
    Ok(input.value)
}

#[capability(
    module = "testkit",
    display_name = "Return String",
    description = "Returns the input string value"
)]
pub fn return_input_string(input: ReturnStringInput) -> Result<String, String> {
    Ok(input.value)
}

#[capability(
    module = "testkit",
    display_name = "Delay",
    description = "Delays execution for the specified number of milliseconds. For durable delays that survive crashes, use the Delay step type instead."
)]
pub fn delay_in_ms(input: DelayInMsInput) -> Result<u64, String> {
    // std::thread::sleep routes to wasi:clocks/monotonic-clock.subscribe-duration
    // under wasm32-wasip2 — idiomatic and host-portable.
    std::thread::sleep(std::time::Duration::from_millis(input.delay_value));
    Ok(input.delay_value)
}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Park Input")]
pub struct ParkInput {
    #[field(
        display_name = "Value",
        description = "The JSON value to give back once the call is made again"
    )]
    pub value: Value,

    #[field(
        display_name = "Wake at",
        description = "When to be called again, in milliseconds since the Unix epoch"
    )]
    pub wake_at: u64,
}

/// Suspends on its first call, keeping `value` as the state to be given
/// back, and completes with it when it is called again: what a test of a
/// workflow that calls an agent that suspends needs of one.
#[capability(
    module = "testkit",
    display_name = "Park",
    description = "Suspends until a time, then returns the input value",
    side_effects = false,
    suspends = true
)]
pub async fn park(
    input: ParkInput,
    context: &runtara_agent_suspension::SuspendContext,
) -> Result<runtara_agent_suspension::Suspendable<Value>, String> {
    use runtara_agent_suspension::{Suspendable, Wake};
    Ok(match context.continuation() {
        None => Suspendable::Suspended {
            wakes: vec![Wake::At(input.wake_at)],
            state: serde_json::to_vec(&input.value).map_err(|e| e.to_string())?,
        },
        Some(kept) => Suspendable::Completed(serde_json::json!({
            "value": serde_json::from_slice::<Value>(kept).map_err(|e| e.to_string())?,
            "resumed": true,
        })),
    })
}

#[capability(
    module = "testkit",
    display_name = "Calculate",
    description = "Evaluate a mathematical expression with variables"
)]
pub fn calculate(input: CalculateInput) -> Result<f64, String> {
    let mut variables: HashMap<String, f64> = HashMap::new();
    for (key, value) in input.variables {
        let num = match &value {
            Value::Number(n) => n
                .as_f64()
                .ok_or_else(|| format!("Variable '{}' has invalid number: {}", key, n))?,
            Value::String(s) => s
                .parse::<f64>()
                .map_err(|_| format!("Variable '{}' cannot be parsed as number: '{}'", key, s))?,
            Value::Null => {
                return Err(format!("Variable '{}' is null", key));
            }
            _ => {
                return Err(format!(
                    "Variable '{}' must be a number or string, got: {:?}",
                    key, value
                ));
            }
        };
        variables.insert(key, num);
    }

    calculate_expression(
        &input.expression,
        &variables,
        input.enable_rounding,
        input.decimal_places,
    )
}

#[capability(
    module = "testkit",
    display_name = "Current ISO Datetime",
    description = "Get the current date/time in ISO format"
)]
pub fn get_current_iso_datetime(_input: GetCurrentIsoDatetimeInput) -> Result<String, String> {
    let (year, month, day, hour, minute, second) = unix_to_datetime(current_unix_timestamp());
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hour, minute, second
    ))
}

fn current_unix_timestamp() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn calculate_expression(
    expression: &str,
    variables: &HashMap<String, f64>,
    enable_rounding: bool,
    decimal_places: Option<u32>,
) -> Result<f64, String> {
    let expr = expression.trim();

    if expr.is_empty() {
        return Err("Expression cannot be null or empty".to_string());
    }

    if enable_rounding
        && let Some(places) = decimal_places
        && places > 15
    {
        return Err("Decimal places cannot exceed 15".to_string());
    }

    let expr_vars = validate_and_extract_variables(expr)?;
    validate_variables_present(&expr_vars, variables)?;

    let substituted = substitute_variables(expr, variables);
    let result = evaluate_simple_expression(&substituted)?;

    if enable_rounding {
        if let Some(places) = decimal_places {
            let multiplier = 10f64.powi(places as i32);
            Ok((result * multiplier).round() / multiplier)
        } else {
            Ok(result)
        }
    } else {
        Ok(result)
    }
}

fn validate_and_extract_variables(expression: &str) -> Result<Vec<String>, String> {
    for ch in expression.chars() {
        if !ch.is_alphanumeric()
            && !matches!(
                ch,
                '+' | '-' | '*' | '/' | '%' | '(' | ')' | '.' | ' ' | '_'
            )
        {
            return Err(format!("Expression contains invalid character: '{}'", ch));
        }
    }

    let mut variables = Vec::new();
    let mut current_var = String::new();
    let mut chars = expression.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch.is_alphabetic() || ch == '_' {
            current_var.push(ch);
            while let Some(&next_ch) = chars.peek() {
                if next_ch.is_alphanumeric() || next_ch == '_' {
                    current_var.push(chars.next().unwrap());
                } else {
                    break;
                }
            }

            if !is_reserved_keyword(&current_var) && !variables.contains(&current_var) {
                variables.push(current_var.clone());
            }
            current_var.clear();
        }
    }

    Ok(variables)
}

fn is_reserved_keyword(word: &str) -> bool {
    matches!(
        word.to_lowercase().as_str(),
        "true" | "false" | "null" | "and" | "or" | "not" | "in" | "is"
    )
}

fn validate_variables_present(
    expr_vars: &[String],
    variables: &HashMap<String, f64>,
) -> Result<(), String> {
    for var in expr_vars {
        if !variables.contains_key(var) {
            return Err(format!(
                "Variable '{}' is not present in the variables map",
                var
            ));
        }
    }
    Ok(())
}

fn substitute_variables(expression: &str, variables: &HashMap<String, f64>) -> String {
    let mut result = String::new();
    let mut chars = expression.chars().peekable();
    let mut current_word = String::new();

    while let Some(ch) = chars.next() {
        if ch.is_alphabetic() || ch == '_' {
            current_word.push(ch);
            while let Some(&next_ch) = chars.peek() {
                if next_ch.is_alphanumeric() || next_ch == '_' {
                    current_word.push(chars.next().unwrap());
                } else {
                    break;
                }
            }

            if let Some(&value) = variables.get(&current_word) {
                result.push_str(&value.to_string());
            } else {
                result.push_str(&current_word);
            }
            current_word.clear();
        } else {
            result.push(ch);
        }
    }

    result
}

fn evaluate_simple_expression(expr: &str) -> Result<f64, String> {
    let expr = expr.replace(' ', "");
    parse_addition(&expr, &mut 0)
}

fn parse_addition(expr: &str, pos: &mut usize) -> Result<f64, String> {
    let mut result = parse_multiplication(expr, pos)?;

    while *pos < expr.len() {
        let ch = expr.chars().nth(*pos).unwrap();
        if ch == '+' {
            *pos += 1;
            result += parse_multiplication(expr, pos)?;
        } else if ch == '-' {
            *pos += 1;
            result -= parse_multiplication(expr, pos)?;
        } else {
            break;
        }
    }

    Ok(result)
}

fn parse_multiplication(expr: &str, pos: &mut usize) -> Result<f64, String> {
    let mut result = parse_unary(expr, pos)?;

    while *pos < expr.len() {
        let ch = expr.chars().nth(*pos).unwrap();
        if ch == '*' {
            *pos += 1;
            result *= parse_unary(expr, pos)?;
        } else if ch == '/' {
            *pos += 1;
            let divisor = parse_unary(expr, pos)?;
            if divisor == 0.0 {
                return Err("Division by zero".to_string());
            }
            result /= divisor;
        } else if ch == '%' {
            *pos += 1;
            result %= parse_unary(expr, pos)?;
        } else {
            break;
        }
    }

    Ok(result)
}

fn parse_unary(expr: &str, pos: &mut usize) -> Result<f64, String> {
    if *pos >= expr.len() {
        return Err("Unexpected end of expression".to_string());
    }

    let ch = expr.chars().nth(*pos).unwrap();

    if ch == '-' {
        *pos += 1;
        return Ok(-parse_primary(expr, pos)?);
    } else if ch == '+' {
        *pos += 1;
        return parse_primary(expr, pos);
    }

    parse_primary(expr, pos)
}

fn parse_primary(expr: &str, pos: &mut usize) -> Result<f64, String> {
    if *pos >= expr.len() {
        return Err("Unexpected end of expression".to_string());
    }

    let ch = expr.chars().nth(*pos).unwrap();

    if ch == '(' {
        *pos += 1;
        let result = parse_addition(expr, pos)?;
        if *pos >= expr.len() || expr.chars().nth(*pos).unwrap() != ')' {
            return Err("Mismatched parentheses".to_string());
        }
        *pos += 1;
        return Ok(result);
    }

    let start = *pos;
    while *pos < expr.len() {
        let c = expr.chars().nth(*pos).unwrap();
        if c.is_numeric() || c == '.' {
            *pos += 1;
        } else {
            break;
        }
    }

    if start == *pos {
        return Err(format!("Expected number at position {}", pos));
    }

    let num_str = &expr[start..*pos];
    num_str
        .parse::<f64>()
        .map_err(|_| format!("Invalid number: {}", num_str))
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let days = days + 719468;
    let era = if days >= 0 { days } else { days - 146096 } / 146097;
    let day_of_era = days - era * 146097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_position = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_position + 2) / 5 + 1;
    let month = month_position + if month_position < 10 { 3 } else { -9 };
    (
        (year + i64::from(month <= 2)) as i32,
        month as u32,
        day as u32,
    )
}

fn unix_to_datetime(timestamp: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = timestamp.div_euclid(86400);
    let remaining = timestamp.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        (remaining / 3600) as u32,
        ((remaining % 3600) / 60) as u32,
        (remaining % 60) as u32,
    )
}

/// The canonical `AgentInfo` for `runtara-agent-bundle-emit` (host only).
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_RANDOM_DOUBLE,
        &__CAPABILITY_META_RETURN_INPUT,
        &__CAPABILITY_META_RETURN_INPUT_STRING,
        &__CAPABILITY_META_DELAY_IN_MS,
        &__CAPABILITY_META_CALCULATE,
        &__CAPABILITY_META_GET_CURRENT_ISO_DATETIME,
        &__CAPABILITY_META_PARK,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "RandomDoubleInput",
            &__INPUT_META_RandomDoubleInput as &InputTypeMeta,
        ),
        ("ReturnInputData", &__INPUT_META_ReturnInputData),
        ("ReturnStringInput", &__INPUT_META_ReturnStringInput),
        ("DelayInMsInput", &__INPUT_META_DelayInMsInput),
        ("CalculateInput", &__INPUT_META_CalculateInput),
        (
            "GetCurrentIsoDatetimeInput",
            &__INPUT_META_GetCurrentIsoDatetimeInput,
        ),
        ("ParkInput", &__INPUT_META_ParkInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = HashMap::new();
    let capabilities = caps
        .iter()
        .map(|cap| {
            capability_to_api_with_types(
                cap,
                input_types.get(cap.input_type).copied(),
                output_types.get(cap.output_type).copied(),
                &output_types,
            )
        })
        .collect();

    AgentInfo {
        id: "testkit".into(),
        name: "Testkit".into(),
        description: "Test-only capabilities for exercising agent dispatch (never shipped).".into(),
        has_side_effects: false,
        supports_connections: false,
        integration_ids: vec![],
        capabilities,
    }
}

runtara_agent_macro::agent_component!(
    agent = "testkit",
    capabilities = [
        random_double,
        return_input,
        return_input_string,
        delay_in_ms,
        calculate,
        get_current_iso_datetime,
        park,
    ],
    suspending = [park],
);
