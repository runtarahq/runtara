// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The required-input check: made on a call's inputs just before the call.
//!
//! Validation can show that a required input is written. It cannot show that what is written
//! gives a value when the program runs. This checks the inputs as they are at the call.

use serde_json::{Value, json};

use crate::tables::RequiredInput;
use crate::value::{RMap, RValue};

/// Why a required input does not count as given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingReason {
    /// The inputs have no such field.
    NotProvided,
    /// The field is there and is `nil`.
    WasNull,
}

impl MissingReason {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotProvided => "STEP_REQUIRED_INPUT_MISSING",
            Self::WasNull => "STEP_REQUIRED_INPUT_NULL",
        }
    }

    pub const fn text(self) -> &'static str {
        match self {
            Self::NotProvided => "not provided",
            Self::WasNull => "was null",
        }
    }
}

/// The step a call belongs to, as an error names it.
#[derive(Debug, Clone, Copy)]
pub struct Step<'a> {
    pub id: &'a str,
    pub name: Option<&'a str>,
    /// The form the step was written as.
    pub kind: &'a str,
    /// The effect called, as its namespace and its member.
    pub namespace: &'a str,
    pub member: &'a str,
}

/// The required inputs that `inputs` does not give, each with why.
pub fn missing<'a>(
    inputs: &RValue,
    required: &'a [RequiredInput],
) -> Vec<(&'a RequiredInput, MissingReason)> {
    let empty = RMap::new();
    let fields = match inputs {
        RValue::Map(map) => map,
        _ => &empty,
    };
    required
        .iter()
        .filter_map(|field| match fields.get_str(&field.name) {
            None => Some((field, MissingReason::NotProvided)),
            Some(RValue::Nil) => Some((field, MissingReason::WasNull)),
            Some(_) => None,
        })
        .collect()
}

/// The error a call fails with when required inputs are missing, or `None` when all are
/// given. It has the shape of an error an effect returns.
pub fn check(step: Step<'_>, inputs: &RValue, required: &[RequiredInput]) -> Option<Value> {
    let missing = missing(inputs, required);
    let (_, first) = missing.first()?;
    let mut message = format!(
        "{} step '{}' is missing required inputs for '{}:{}':\n",
        step.kind, step.id, step.namespace, step.member
    );
    for (field, reason) in &missing {
        message.push_str(&format!(
            "  - {} ({}) [{}]\n",
            field.name,
            field.data_type,
            reason.text()
        ));
    }
    let inputs: Vec<Value> = missing
        .iter()
        .map(|(field, reason)| {
            json!({
                "field": field.name,
                "expectedType": field.data_type,
                "description": null,
                "reason": reason.text(),
                "code": reason.code(),
            })
        })
        .collect();
    Some(json!({
        "code": first.code(),
        "message": message,
        "category": "permanent",
        "severity": "error",
        "stepId": step.id,
        "stepName": step.name,
        "stepType": step.kind,
        "agentId": step.namespace,
        "capabilityId": step.member,
        "missingInputs": inputs,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::decode;

    fn required() -> Vec<RequiredInput> {
        vec![RequiredInput {
            name: "url".to_string(),
            data_type: "string".to_string(),
        }]
    }

    const STEP: Step<'static> = Step {
        id: "fetch",
        name: Some("Fetch"),
        kind: "Agent",
        namespace: "http",
        member: "http-request",
    };

    fn checked(inputs: Value) -> Option<Value> {
        check(STEP, &decode(&inputs).unwrap(), &required())
    }

    #[test]
    fn an_input_that_is_given_passes() {
        assert_eq!(checked(json!({"url": "https://example.com"})), None);
        assert_eq!(checked(json!({"url": false})), None);
    }

    #[test]
    fn an_input_that_is_absent_is_missing() {
        let error = checked(json!({})).unwrap();
        assert_eq!(error["code"], "STEP_REQUIRED_INPUT_MISSING");
        assert_eq!(error["category"], "permanent");
        assert_eq!(error["stepId"], "fetch");
        assert_eq!(error["stepName"], "Fetch");
        assert_eq!(error["stepType"], "Agent");
        assert_eq!(error["agentId"], "http");
        assert_eq!(error["capabilityId"], "http-request");
        assert_eq!(error["missingInputs"][0]["field"], "url");
        assert_eq!(error["missingInputs"][0]["reason"], "not provided");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("- url (string) [not provided]")
        );
        // Inputs that are not a map give nothing.
        assert_eq!(
            checked(json!(5)).unwrap()["code"],
            "STEP_REQUIRED_INPUT_MISSING"
        );
    }

    #[test]
    fn an_input_that_is_nil_is_null() {
        let error = checked(json!({"url": null})).unwrap();
        assert_eq!(error["code"], "STEP_REQUIRED_INPUT_NULL");
        assert_eq!(
            error["missingInputs"][0]["code"],
            "STEP_REQUIRED_INPUT_NULL"
        );
        assert_eq!(error["missingInputs"][0]["reason"], "was null");
    }
}
