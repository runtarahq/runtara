// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The request settings (tool choice, stop sequences, caching, reasoning),
//! the stop reason and cache counts, as each provider reads and writes them.
//! Anthropic's are in its own module.

use serde_json::{Value, json};

use crate::OneOrMany;
use crate::completion::{
    CompletionRequest, CompletionRequestBuilder, Reasoning, ReasoningEffort, RequestSettings,
    StopReason, ToolChoice,
};
use crate::message::{Message, ToolResult, ToolResultContent, UserContent};
use crate::providers::{bedrock, gemini, openai};
use crate::types::ToolDefinition;

fn asked(settings: RequestSettings) -> CompletionRequest {
    CompletionRequestBuilder::new(Message::user("hi"))
        .preamble("Be brief.")
        .tool(ToolDefinition {
            name: "lookup".into(),
            description: "Look up".into(),
            parameters: json!({"type": "object"}),
        })
        .settings(settings)
        .build()
}

fn all(tool_choice: ToolChoice) -> RequestSettings {
    RequestSettings {
        tool_choice: Some(tool_choice),
        stop: vec!["END".into()],
        cache: true,
        reasoning: Some(Reasoning {
            effort: Some(ReasoningEffort::High),
            budget_tokens: None,
        }),
    }
}

#[test]
fn openai_takes_the_settings_and_reports_why_it_stopped() {
    let model = openai::Client::new("k")
        .completion_model("gpt-5")
        .on_openai_api(true);
    let body = model
        .build_request_body(asked(all(ToolChoice::Required)))
        .unwrap();
    assert_eq!(body["tool_choice"], "required");
    assert_eq!(body["stop"], json!(["END"]));
    assert_eq!(body["reasoning_effort"], "high");

    let body = model
        .build_request_body(asked(all(ToolChoice::Tool("lookup".into()))))
        .unwrap();
    assert_eq!(
        body["tool_choice"],
        json!({"type": "function", "function": {"name": "lookup"}})
    );

    let answered = model
        .parse_json(json!({
            "choices": [{"message": {"content": "cut"}, "finish_reason": "length"}],
            "usage": {"prompt_tokens": 50, "completion_tokens": 5, "total_tokens": 55,
                      "prompt_tokens_details": {"cached_tokens": 40}}
        }))
        .unwrap();
    assert_eq!(answered.stop_reason, Some(StopReason::MaxTokens));
    assert_eq!(answered.usage.unwrap().cache_read_tokens, 40);

    let called = model
        .parse_json(json!({
            "choices": [{"message": {"tool_calls": [{"id": "c1", "function":
                {"name": "lookup", "arguments": "{}"}}]}, "finish_reason": "tool_calls"}]
        }))
        .unwrap();
    assert_eq!(called.stop_reason, Some(StopReason::ToolUse));
}

#[test]
fn gemini_takes_the_settings_and_reports_why_it_stopped() {
    let model = gemini::Client::from_connection_id("c").completion_model(None);
    let body = model
        .build_request_body(asked(all(ToolChoice::Tool("lookup".into()))))
        .unwrap();
    assert_eq!(
        body["toolConfig"]["functionCallingConfig"],
        json!({"mode": "ANY", "allowedFunctionNames": ["lookup"]})
    );
    assert_eq!(body["generationConfig"]["stopSequences"], json!(["END"]));
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({"thinkingLevel": "high"})
    );

    let mut budget = all(ToolChoice::None);
    budget.reasoning = Some(Reasoning {
        effort: None,
        budget_tokens: Some(1024),
    });
    let body = model.build_request_body(asked(budget)).unwrap();
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({"thinkingBudget": 1024})
    );
    assert_eq!(
        body["toolConfig"]["functionCallingConfig"]["mode"],
        json!("NONE")
    );

    // Gemini says STOP when it calls a function.
    let called = model
        .parse_response(json!({
            "candidates": [{"content": {"role": "model", "parts": [
                {"functionCall": {"name": "lookup", "args": {}}}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 30, "candidatesTokenCount": 3,
                              "cachedContentTokenCount": 25}
        }))
        .unwrap();
    assert_eq!(called.stop_reason, Some(StopReason::ToolUse));
    assert_eq!(called.usage.unwrap().cache_read_tokens, 25);
}

#[test]
fn bedrock_takes_the_settings_and_reports_why_it_stopped() {
    let claude = bedrock::Client::from_connection_id("c")
        .completion_model(Some("us.anthropic.claude-sonnet-4-5-20250929-v1:0"));
    let body = claude
        .build_request_body(asked(all(ToolChoice::Required)))
        .unwrap();
    assert_eq!(body["toolConfig"]["toolChoice"], json!({"any": {}}));
    assert_eq!(body["inferenceConfig"]["stopSequences"], json!(["END"]));
    assert_eq!(
        body["additionalModelRequestFields"],
        json!({"thinking": {"type": "enabled", "budget_tokens": 24576}})
    );
    assert_eq!(body["inferenceConfig"]["maxTokens"], json!(24576 + 8192));
    let cache = json!({"cachePoint": {"type": "default"}});
    assert_eq!(body["system"][1], cache);
    assert_eq!(body["toolConfig"]["tools"][1], cache);
    assert_eq!(body["messages"][0]["content"][1], cache);

    // Bedrock has no way to forbid the tools it is given.
    assert!(
        claude
            .build_request_body(asked(all(ToolChoice::None)))
            .is_err()
    );

    // A failed tool's result, and thinking, go back as Bedrock marks them.
    let mut turn = asked(RequestSettings::default());
    turn.chat_history = vec![Message::User {
        content: OneOrMany::one(UserContent::ToolResult(ToolResult {
            id: "t1".into(),
            content: OneOrMany::one(ToolResultContent::text("timed out")),
            is_error: true,
        })),
    }];
    let body = claude.build_request_body(turn).unwrap();
    assert_eq!(
        body["messages"][0]["content"][0]["toolResult"]["status"],
        "error"
    );

    let answered = claude
        .parse_response(json!({
            "output": {"message": {"role": "assistant", "content": [
                {"reasoningContent": {"reasoningText": {"text": "hmm", "signature": "s"}}},
                {"text": "done"}]}},
            "stopReason": "end_turn",
            "usage": {"inputTokens": 5, "outputTokens": 2, "cacheReadInputTokens": 90}
        }))
        .unwrap();
    assert_eq!(answered.stop_reason, Some(StopReason::End));
    let usage = answered.usage.clone().unwrap();
    assert_eq!((usage.prompt_tokens, usage.cache_read_tokens), (95, 90));
    assert_eq!(
        crate::message::assistant_text(answered.choice.iter()).as_deref(),
        Some("done")
    );
    let mut next = asked(RequestSettings::default());
    next.chat_history = vec![
        Message::user("first"),
        Message::Assistant {
            content: answered.choice,
        },
    ];
    let body = claude.build_request_body(next).unwrap();
    assert_eq!(
        body["messages"][1]["content"][0],
        json!({"reasoningContent": {"reasoningText": {"text": "hmm", "signature": "s"}}})
    );
}

#[test]
fn a_document_a_tool_returns_is_read_by_every_provider() {
    let doc = crate::message::DocumentRef {
        blob_id: "blob_r".into(),
        filename: Some("receipt.png".into()),
        content_type: "image/png".into(),
        size_bytes: Some(10),
    };
    let mut turn = asked(RequestSettings::default());
    turn.chat_history = vec![
        Message::user("Fetch the receipt."),
        Message::Assistant {
            content: OneOrMany::one(crate::message::AssistantContent::tool_call(
                "t1",
                "lookup",
                json!({}),
            )),
        },
        Message::User {
            content: OneOrMany::one(UserContent::ToolResult(ToolResult {
                id: "t1".into(),
                content: OneOrMany::many(vec![
                    ToolResultContent::text("Here it is."),
                    ToolResultContent::Document(doc),
                ])
                .unwrap(),
                is_error: false,
            })),
        },
    ];
    let marker = "runtara-blob-base64:blob_r";
    let carries = |body: &Value| body.to_string().contains(marker);

    let openai = openai::Client::new("k").completion_model("gpt-5");
    let body = openai.build_request_body(turn.clone()).unwrap();
    assert!(carries(&body));
    // A tool message takes only text: the image follows in a user message.
    let messages = body["messages"].as_array().unwrap();
    let tool = messages.iter().position(|m| m["role"] == "tool").unwrap();
    assert_eq!(messages[tool + 1]["role"], "user");

    let gemini = gemini::Client::from_connection_id("c").completion_model(None);
    assert!(carries(&gemini.build_request_body(turn.clone()).unwrap()));

    let bedrock = bedrock::Client::from_connection_id("c").completion_model(None);
    let body = bedrock.build_request_body(turn).unwrap();
    assert_eq!(
        body["messages"][2]["content"][0]["toolResult"]["content"][1]["image"]["format"],
        "png"
    );
}

/// A thinking model can spend every token thinking: the answer is then
/// empty and cut off, not an error.
#[test]
fn an_answer_cut_off_before_it_began_is_empty_not_an_error() {
    let model = openai::Client::new("k").completion_model("m");
    let cut = model
        .parse_json(json!({
            "choices": [{"message": {"content": null}, "finish_reason": "length"}]
        }))
        .unwrap();
    assert_eq!(cut.stop_reason, Some(StopReason::MaxTokens));
    assert_eq!(
        crate::message::assistant_text(cut.choice.iter()).as_deref(),
        Some("")
    );
    // An empty answer for any other reason still is an error.
    assert!(
        model
            .parse_json(json!({
                "choices": [{"message": {"content": null}, "finish_reason": "stop"}]
            }))
            .is_err()
    );
}

/// A stop sequence met before the answer began (a thinking model can meet it
/// in its thinking) ends an empty answer, which is not an error.
#[test]
fn an_answer_a_stop_sequence_cut_before_it_began_is_empty() {
    let model = openai::Client::new("k").completion_model("m");
    let answered = model
        .parse_response_for_test(
            json!({"choices": [{"message": {"content": ""}, "finish_reason": "stop"}]}),
            true,
        )
        .unwrap();
    assert_eq!(answered.stop_reason, Some(StopReason::StopSequence));
    // Without stop sequences of its own, an empty end is no answer.
    assert!(
        model
            .parse_response_for_test(
                json!({"choices": [{"message": {"content": ""}, "finish_reason": "stop"}]}),
                false,
            )
            .is_err()
    );
}

/// Gemini says MAX_TOKENS with no parts when its thinking took every token:
/// an empty answer, cut off, not an error.
#[test]
fn a_gemini_answer_cut_off_while_thinking_is_empty() {
    let model = gemini::Client::from_connection_id("c").completion_model(None);
    let cut = model
        .parse_response(json!({
            "candidates": [{"content": {"role": "model"}, "finishReason": "MAX_TOKENS"}],
            "usageMetadata": {"promptTokenCount": 5, "thoughtsTokenCount": 8}
        }))
        .unwrap();
    assert_eq!(cut.stop_reason, Some(StopReason::MaxTokens));
    assert_eq!(
        crate::message::assistant_text(cut.choice.iter()).as_deref(),
        Some("")
    );
}

/// Gemini says STOP for a stop sequence: an empty answer to a request with
/// stop sequences is one the sequence cut before it began.
#[test]
fn a_gemini_answer_a_stop_sequence_cut_before_it_began_is_empty() {
    let model = gemini::Client::from_connection_id("c").completion_model(None);
    let empty = json!({"candidates": [{"content": {"role": "model"}, "finishReason": "STOP"}]});
    let cut = model.parse_response_for(empty.clone(), true).unwrap();
    assert_eq!(cut.stop_reason, Some(StopReason::StopSequence));
    assert!(model.parse_response_for(empty, false).is_err());
}

/// A reasoning setting with nothing in it is no setting, for every provider.
#[test]
fn an_empty_reasoning_setting_is_none() {
    let empty = RequestSettings {
        reasoning: Some(Reasoning::default()),
        ..Default::default()
    };
    let body = openai::Client::new("k")
        .completion_model("m")
        .build_request_body(asked(empty.clone()))
        .unwrap();
    assert!(body.get("reasoning_effort").is_none());
    let body = gemini::Client::from_connection_id("c")
        .completion_model(None)
        .build_request_body(asked(empty.clone()))
        .unwrap();
    assert!(body["generationConfig"].get("thinkingConfig").is_none());
    let body = bedrock::Client::from_connection_id("c")
        .completion_model(Some("us.anthropic.claude-sonnet-4-5-20250929-v1:0"))
        .build_request_body(asked(empty))
        .unwrap();
    assert!(body.get("additionalModelRequestFields").is_none());
}

/// No tool choice without tools: there is nothing to choose, and providers
/// refuse it.
#[test]
fn a_tool_choice_without_tools_is_not_sent() {
    let settings = RequestSettings {
        tool_choice: Some(ToolChoice::Required),
        ..Default::default()
    };
    let bare = || {
        CompletionRequestBuilder::new(Message::user("hi"))
            .settings(settings.clone())
            .build()
    };
    let body = openai::Client::new("k")
        .completion_model("m")
        .build_request_body(bare())
        .unwrap();
    assert!(body.get("tool_choice").is_none());
    let body = gemini::Client::from_connection_id("c")
        .completion_model(None)
        .build_request_body(bare())
        .unwrap();
    assert!(body.get("toolConfig").is_none());
}

/// A turn's tool results stay together on OpenAI: the documents a tool
/// returned follow the last of them, never between two.
#[test]
fn openai_keeps_a_turns_tool_results_together() {
    let doc = crate::message::DocumentRef {
        blob_id: "blob_r".into(),
        filename: None,
        content_type: "image/png".into(),
        size_bytes: Some(10),
    };
    let result = |id: &str, parts: Vec<ToolResultContent>| {
        UserContent::ToolResult(ToolResult {
            id: id.into(),
            content: OneOrMany::many(parts).unwrap(),
            is_error: false,
        })
    };
    let mut turn = asked(RequestSettings::default());
    turn.chat_history = vec![
        Message::user("Fetch both."),
        Message::Assistant {
            content: OneOrMany::many(vec![
                crate::message::AssistantContent::tool_call("c1", "lookup", json!({})),
                crate::message::AssistantContent::tool_call("c2", "lookup", json!({})),
            ])
            .unwrap(),
        },
        Message::User {
            content: OneOrMany::one(result(
                "c1",
                vec![
                    ToolResultContent::text("one"),
                    ToolResultContent::Document(doc),
                ],
            )),
        },
        Message::User {
            content: OneOrMany::one(result("c2", vec![ToolResultContent::text("two")])),
        },
    ];
    let body = openai::Client::new("k")
        .completion_model("m")
        .build_request_body(turn)
        .unwrap();
    let roles: Vec<&str> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles[..5], ["system", "user", "assistant", "tool", "tool"]);
    assert_eq!(roles[5], "user");
    assert!(!body.to_string().contains("__runtara"));
}

/// Bedrock gets one message per turn: consecutive messages of one role are
/// made one, as Converse requires.
#[test]
fn bedrock_makes_consecutive_messages_of_one_role_one() {
    let mut turn = asked(RequestSettings::default());
    turn.chat_history = vec![
        Message::user("first"),
        // An answer cut off before it began is no message to Bedrock.
        Message::Assistant {
            content: OneOrMany::one(crate::message::AssistantContent::text("")),
        },
        Message::user("fix it"),
    ];
    let body = bedrock::Client::from_connection_id("c")
        .completion_model(None)
        .build_request_body(turn)
        .unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["content"].as_array().unwrap().len(), 3);
}

/// Bedrock models take cache points where they can: Nova none in its tools,
/// other models none at all.
#[test]
fn bedrock_asks_each_model_to_cache_only_where_it_can() {
    let cached = RequestSettings {
        cache: true,
        ..Default::default()
    };
    let point = json!({"cachePoint": {"type": "default"}});
    let nova = bedrock::Client::from_connection_id("c")
        .completion_model(Some("amazon.nova-pro-v1:0"))
        .build_request_body(asked(cached.clone()))
        .unwrap();
    assert_eq!(nova["system"][1], point);
    assert!(
        !nova["toolConfig"]["tools"]
            .to_string()
            .contains("cachePoint")
    );
    let llama = bedrock::Client::from_connection_id("c")
        .completion_model(Some("meta.llama3-70b-instruct-v1:0"))
        .build_request_body(asked(cached))
        .unwrap();
    assert!(!llama.to_string().contains("cachePoint"));
}
