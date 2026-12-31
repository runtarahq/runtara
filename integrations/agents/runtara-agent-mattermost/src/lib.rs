//! Mattermost integration agent — WebAssembly component.
//!
//! A bot account on a Mattermost server, through its REST API (`/api/v4`):
//! post to a channel or a thread, message a person directly, edit a post (to
//! show a decision was taken), read a thread and its reactions (a person's
//! answer), and find users and channels by name.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The connection (`mattermost_bot_token`) names the server; seal attaches
//! the bot's token. Ordinary component instances never receive secrets.
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::Duration;

const INTEGRATION: &str = "mattermost";

// ============================================================================
// Shared helpers
// ============================================================================

fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent(
            "MATTERMOST_MISSING_CONNECTION",
            "A Mattermost connection is required",
        )
        .with_attr("integration", INTEGRATION)
    })
}

fn invalid(what: &str, value: &str) -> AgentError {
    AgentError::permanent(
        "MATTERMOST_INVALID_INPUT",
        format!("`{value}` is no {what}"),
    )
    .with_attr("integration", INTEGRATION)
}

/// A Mattermost id: 26 lowercase letters and digits.
fn is_id(text: &str) -> bool {
    text.len() == 26
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn check_id(what: &str, id: &str) -> Result<(), AgentError> {
    if is_id(id) {
        Ok(())
    } else {
        Err(invalid(what, id))
    }
}

/// A team's, a channel's or a user's name: lowercase letters, digits, `.`,
/// `_` and `-`.
fn check_name(what: &str, name: &str) -> Result<(), AgentError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_' || b == b'-'
        });
    if valid {
        Ok(())
    } else {
        Err(invalid(what, name))
    }
}

/// `text` as one path segment: everything but unreserved characters
/// percent-encoded.
fn segment(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Sends a request to the server: its JSON answer.
async fn send(
    connection: &RawConnection,
    method: &str,
    path: &str,
    query: &[(&str, String)],
    body: Option<&Value>,
) -> Result<Value, AgentError> {
    let mut request = runtara_http::HttpClient::with_timeout(Duration::from_secs(30))
        .request(method, path)
        .header("Accept", "application/json")
        .connection_id(&connection.connection_id);
    for (name, value) in query {
        request = request.query(name, value);
    }
    if let Some(body) = body {
        let bytes = serde_json::to_vec(body).map_err(|e| {
            AgentError::permanent("MATTERMOST_SERIALIZATION_ERROR", e.to_string())
                .with_attr("integration", INTEGRATION)
        })?;
        request = request
            .header("Content-Type", "application/json")
            .body_bytes(&bytes);
    }
    let response = request.call_agent_async().await.map_err(|e| {
        AgentError::transient(
            "MATTERMOST_NETWORK_ERROR",
            format!("Mattermost {method} {path}: {e}"),
        )
        .with_attr("integration", INTEGRATION)
    })?;
    let answer: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if (200..300).contains(&response.status) {
        return Ok(answer);
    }
    Err(mattermost_error(
        response.status,
        &answer,
        response
            .headers
            .get("x-ratelimit-reset")
            .and_then(|value| value.parse::<u64>().ok()),
    )
    .with_attr("path", path))
}

/// What the server's error means to a workflow. It answers
/// `{id, message, status_code}`, the id naming the error.
fn mattermost_error(status: u16, answer: &Value, reset_s: Option<u64>) -> AgentError {
    let id = answer["id"].as_str().unwrap_or_default();
    let message = truncate(
        answer["message"]
            .as_str()
            .filter(|message| !message.is_empty())
            .unwrap_or(&format!("HTTP {status}")),
        512,
    );
    let error = match status {
        401 => AgentError::permanent(
            "MATTERMOST_INVALID_CREDENTIALS",
            format!("Mattermost refused the bot's token: {message}"),
        ),
        403 => AgentError::permanent("MATTERMOST_PERMISSION_DENIED", message),
        404 => AgentError::permanent("MATTERMOST_NOT_FOUND", message),
        429 => {
            let error = AgentError::transient("MATTERMOST_RATE_LIMITED", message);
            match reset_s {
                Some(seconds) => error.with_retry_after_ms(seconds.max(1) * 1000),
                None => error,
            }
        }
        500..=599 => AgentError::transient("MATTERMOST_SERVER_ERROR", message),
        _ => AgentError::permanent("MATTERMOST_VALIDATION_ERROR", message),
    };
    error
        .with_attr("integration", INTEGRATION)
        .with_attr("status_code", status.to_string())
        .with_attr("error_id", id)
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The path that finds a user by what a workflow knows of them: an email,
/// an id, or a username (with or without its `@`).
fn user_path(user: &str) -> Result<String, AgentError> {
    let user = user.trim();
    if user.contains('@') && !user.starts_with('@') {
        return Ok(format!("/api/v4/users/email/{}", segment(user)));
    }
    if is_id(user) {
        return Ok(format!("/api/v4/users/{user}"));
    }
    let username = user.trim_start_matches('@');
    check_name("username", username)?;
    Ok(format!("/api/v4/users/username/{username}"))
}

/// The body of a new post or a patch: the text, and the attachments (with
/// their buttons and menus) and other props.
fn post_body(
    message: Option<&str>,
    attachments: Option<&Vec<Value>>,
    props: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let mut body = Map::new();
    if let Some(message) = message {
        body.insert("message".into(), json!(message));
    }
    let mut all_props = props.cloned().unwrap_or_default();
    if let Some(attachments) = attachments {
        all_props.insert("attachments".into(), json!(attachments));
    }
    if !all_props.is_empty() {
        body.insert("props".into(), Value::Object(all_props));
    }
    body
}

/// A thread's or a list's posts in the order the server gives (`order`, the
/// ids, and `posts`, by id).
fn ordered_posts(answer: &Value) -> Vec<Value> {
    let posts = &answer["posts"];
    let mut ordered: Vec<Value> = answer["order"]
        .as_array()
        .map(|order| {
            order
                .iter()
                .filter_map(|id| id.as_str().and_then(|id| posts.get(id)).cloned())
                .collect()
        })
        .unwrap_or_default();
    // Oldest first, as a person reads a thread.
    ordered.sort_by_key(|post| post["create_at"].as_i64().unwrap_or_default());
    ordered
}

// ============================================================================
// Post
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Mattermost Post Message Input")]
pub struct PostMessageInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Channel ID",
        description = "The channel to post in (Find Channel gives it by name)"
    )]
    pub channel_id: String,

    #[field(
        display_name = "Message",
        description = "The text, in Markdown; @username mentions notify",
        example = "Order #42 needs approval, @approver"
    )]
    pub message: String,

    #[field(
        display_name = "Reply To",
        description = "A post's id, to reply in its thread"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,

    #[field(
        display_name = "Attachments",
        description = "Message attachments: a colored block with a title, text and fields",
        example = r##"[{"color": "#2D8CFF", "title": "Order #42", "fields": [{"title": "Total", "value": "100.00 EUR", "short": true}]}]"##
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,

    #[field(
        display_name = "Props",
        description = "Other properties of the post, kept with it (readable by whoever reads the post)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props: Option<Map<String, Value>>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Mattermost Post")]
pub struct PostOutput {
    #[field(display_name = "Post ID", description = "The post's id")]
    pub post_id: String,

    #[field(display_name = "Channel ID", description = "The channel it is in")]
    pub channel_id: String,

    #[field(
        display_name = "Post",
        description = "The post, as the server keeps it"
    )]
    pub post: Value,
}

fn post_output(post: Value) -> PostOutput {
    PostOutput {
        post_id: post["id"].as_str().unwrap_or_default().to_owned(),
        channel_id: post["channel_id"].as_str().unwrap_or_default().to_owned(),
        post,
    }
}

async fn create_post(
    connection: &RawConnection,
    channel_id: &str,
    root_id: Option<&str>,
    body: Map<String, Value>,
) -> Result<PostOutput, AgentError> {
    let mut body = body;
    body.insert("channel_id".into(), json!(channel_id));
    if let Some(root_id) = root_id.filter(|root| !root.is_empty()) {
        check_id("post id", root_id)?;
        body.insert("root_id".into(), json!(root_id));
    }
    let post = send(
        connection,
        "POST",
        "/api/v4/posts",
        &[],
        Some(&Value::Object(body)),
    )
    .await?;
    Ok(post_output(post))
}

#[capability(
    id = "post-message",
    module = "mattermost",
    display_name = "Post a Message",
    description = "Post in a channel, or reply in a thread",
    side_effects = true
)]
pub async fn post_message(input: PostMessageInput) -> Result<PostOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_id("channel id", &input.channel_id)?;
    let body = post_body(
        Some(&input.message),
        input.attachments.as_ref(),
        input.props.as_ref(),
    );
    create_post(
        connection,
        &input.channel_id,
        input.root_id.as_deref(),
        body,
    )
    .await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Mattermost Direct Message Input")]
pub struct DirectMessageInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "User",
        description = "Whom to message: their username, email or id",
        example = "approver"
    )]
    pub user: String,

    #[field(
        display_name = "Message",
        description = "The text, in Markdown",
        example = "Order #42 needs your approval: reply yes or no"
    )]
    pub message: String,

    #[field(
        display_name = "Attachments",
        description = "Message attachments: a colored block with a title, text and fields"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,
}

#[capability(
    id = "send-direct-message",
    module = "mattermost",
    display_name = "Send a Direct Message",
    description = "Message a person directly, as the bot",
    side_effects = true
)]
pub async fn send_direct_message(input: DirectMessageInput) -> Result<PostOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let user = send(connection, "GET", &user_path(&input.user)?, &[], None).await?;
    let me = send(connection, "GET", "/api/v4/users/me", &[], None).await?;
    let channel = send(
        connection,
        "POST",
        "/api/v4/channels/direct",
        &[],
        Some(&json!([me["id"], user["id"]])),
    )
    .await?;
    let channel_id = channel["id"].as_str().unwrap_or_default().to_owned();
    let body = post_body(Some(&input.message), input.attachments.as_ref(), None);
    create_post(connection, &channel_id, None, body).await
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Mattermost Update Post Input")]
pub struct UpdatePostInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(display_name = "Post ID", description = "The bot's post to edit")]
    pub post_id: String,

    #[field(
        display_name = "Message",
        description = "The new text; left as it is when empty",
        example = "Order #42: approved by @approver"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    #[field(
        display_name = "Attachments",
        description = "The new attachments; an empty list removes them"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,
}

#[capability(
    id = "update-post",
    module = "mattermost",
    display_name = "Update a Post",
    description = "Edit a post's text or attachments, as to show a decision was taken",
    side_effects = true
)]
pub async fn update_post(input: UpdatePostInput) -> Result<PostOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_id("post id", &input.post_id)?;
    let body = post_body(input.message.as_deref(), input.attachments.as_ref(), None);
    let post = send(
        connection,
        "PUT",
        &format!("/api/v4/posts/{}/patch", input.post_id),
        &[],
        Some(&Value::Object(body)),
    )
    .await?;
    Ok(post_output(post))
}

// ============================================================================
// Read: posts, threads, reactions
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Mattermost Post Input")]
pub struct PostInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(display_name = "Post ID", description = "The post's id")]
    pub post_id: String,
}

#[capability(
    id = "get-post",
    summary = "Read a post.",
    module = "mattermost",
    display_name = "Get a Post",
    description = "Read a post"
)]
pub async fn get_post(input: PostInput) -> Result<PostOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_id("post id", &input.post_id)?;
    let post = send(
        connection,
        "GET",
        &format!("/api/v4/posts/{}", input.post_id),
        &[],
        None,
    )
    .await?;
    Ok(post_output(post))
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Mattermost Thread")]
pub struct ThreadOutput {
    #[field(
        display_name = "Posts",
        description = "The thread's posts, oldest first: the root, then its replies"
    )]
    pub posts: Vec<Value>,

    #[field(
        display_name = "Replies",
        description = "How many replies the thread has"
    )]
    pub reply_count: usize,
}

#[capability(
    id = "get-thread",
    module = "mattermost",
    display_name = "Get a Thread",
    description = "Read a post and its replies, as to see how a person answered"
)]
pub async fn get_thread(input: PostInput) -> Result<ThreadOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_id("post id", &input.post_id)?;
    let answer = send(
        connection,
        "GET",
        &format!("/api/v4/posts/{}/thread", input.post_id),
        &[],
        None,
    )
    .await?;
    let posts = ordered_posts(&answer);
    Ok(ThreadOutput {
        reply_count: posts.len().saturating_sub(1),
        posts,
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Mattermost Reaction Input")]
pub struct ReactionInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(display_name = "Post ID", description = "The post to react to")]
    pub post_id: String,

    #[field(
        display_name = "Emoji",
        description = "The emoji's name, without colons",
        example = "white_check_mark"
    )]
    pub emoji_name: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Mattermost Reaction")]
pub struct ReactionOutput {
    #[field(display_name = "Reaction", description = "The reaction")]
    pub reaction: Value,
}

#[capability(
    id = "add-reaction",
    module = "mattermost",
    display_name = "Add a Reaction",
    description = "React to a post with an emoji, as the bot",
    side_effects = true
)]
pub async fn add_reaction(input: ReactionInput) -> Result<ReactionOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_id("post id", &input.post_id)?;
    let emoji = input.emoji_name.trim_matches(':');
    check_name("emoji name", emoji)?;
    let me = send(connection, "GET", "/api/v4/users/me", &[], None).await?;
    let reaction = send(
        connection,
        "POST",
        "/api/v4/reactions",
        &[],
        Some(&json!({"user_id": me["id"], "post_id": input.post_id, "emoji_name": emoji})),
    )
    .await?;
    Ok(ReactionOutput { reaction })
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Mattermost Reactions")]
pub struct ReactionsOutput {
    #[field(
        display_name = "Reactions",
        description = "Who reacted with what: user_id and emoji_name of each"
    )]
    pub reactions: Vec<Value>,
}

#[capability(
    id = "get-reactions",
    module = "mattermost",
    display_name = "Get Reactions",
    description = "Read a post's reactions, as to see who approved"
)]
pub async fn get_reactions(input: PostInput) -> Result<ReactionsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_id("post id", &input.post_id)?;
    let answer = send(
        connection,
        "GET",
        &format!("/api/v4/posts/{}/reactions", input.post_id),
        &[],
        None,
    )
    .await?;
    Ok(ReactionsOutput {
        // No reactions is `null`.
        reactions: answer.as_array().cloned().unwrap_or_default(),
    })
}

// ============================================================================
// Find users and channels
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Mattermost Find User Input")]
pub struct FindUserInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "User",
        description = "Their username, email or id",
        example = "approver"
    )]
    pub user: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Mattermost User")]
pub struct UserOutput {
    #[field(display_name = "User ID", description = "The user's id")]
    pub user_id: String,

    #[field(display_name = "Username", description = "The user's username")]
    pub username: String,

    #[field(
        display_name = "User",
        description = "The user, as the server shows them to the bot"
    )]
    pub user: Value,
}

#[capability(
    id = "find-user",
    summary = "Find a Mattermost user by username or email.",
    module = "mattermost",
    display_name = "Find a User",
    description = "Find a user by username, email or id"
)]
pub async fn find_user(input: FindUserInput) -> Result<UserOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let user = send(connection, "GET", &user_path(&input.user)?, &[], None).await?;
    Ok(UserOutput {
        user_id: user["id"].as_str().unwrap_or_default().to_owned(),
        username: user["username"].as_str().unwrap_or_default().to_owned(),
        user,
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Mattermost Find Channel Input")]
pub struct FindChannelInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Team",
        description = "The team's name, as in its address",
        example = "operations"
    )]
    pub team: String,

    #[field(
        display_name = "Channel",
        description = "The channel's name, as in its address",
        example = "approvals"
    )]
    pub channel: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Mattermost Channel")]
pub struct ChannelOutput {
    #[field(display_name = "Channel ID", description = "The channel's id")]
    pub channel_id: String,

    #[field(display_name = "Channel", description = "The channel")]
    pub channel: Value,
}

#[capability(
    id = "find-channel",
    module = "mattermost",
    display_name = "Find a Channel",
    description = "Find a channel by its team's and its own name"
)]
pub async fn find_channel(input: FindChannelInput) -> Result<ChannelOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_name("team name", &input.team)?;
    check_name("channel name", &input.channel)?;
    let channel = send(
        connection,
        "GET",
        &format!(
            "/api/v4/teams/name/{}/channels/name/{}",
            input.team, input.channel
        ),
        &[],
        None,
    )
    .await?;
    Ok(ChannelOutput {
        channel_id: channel["id"].as_str().unwrap_or_default().to_owned(),
        channel,
    })
}

// ============================================================================
// AgentInfo assembler (host-only; the wasm binary doesn't need it)
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_POST_MESSAGE,
        &__CAPABILITY_META_SEND_DIRECT_MESSAGE,
        &__CAPABILITY_META_UPDATE_POST,
        &__CAPABILITY_META_GET_POST,
        &__CAPABILITY_META_GET_THREAD,
        &__CAPABILITY_META_ADD_REACTION,
        &__CAPABILITY_META_GET_REACTIONS,
        &__CAPABILITY_META_FIND_USER,
        &__CAPABILITY_META_FIND_CHANNEL,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "PostMessageInput",
            &__INPUT_META_PostMessageInput as &InputTypeMeta,
        ),
        ("DirectMessageInput", &__INPUT_META_DirectMessageInput),
        ("UpdatePostInput", &__INPUT_META_UpdatePostInput),
        ("PostInput", &__INPUT_META_PostInput),
        ("ReactionInput", &__INPUT_META_ReactionInput),
        ("FindUserInput", &__INPUT_META_FindUserInput),
        ("FindChannelInput", &__INPUT_META_FindChannelInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        ("PostOutput", &__OUTPUT_META_PostOutput as &OutputTypeMeta),
        ("ThreadOutput", &__OUTPUT_META_ThreadOutput),
        ("ReactionOutput", &__OUTPUT_META_ReactionOutput),
        ("ReactionsOutput", &__OUTPUT_META_ReactionsOutput),
        ("UserOutput", &__OUTPUT_META_UserOutput),
        ("ChannelOutput", &__OUTPUT_META_ChannelOutput),
    ]
    .into_iter()
    .collect();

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
        id: "mattermost".into(),
        name: "Mattermost".into(),
        description: "Mattermost as a bot: post to channels and threads, message people \
                      directly, edit posts, read threads and reactions, find users and channels"
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["mattermost_bot_token".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "mattermost",
    capabilities = [
        post_message,
        send_direct_message,
        update_post,
        get_post,
        get_thread,
        add_reaction,
        get_reactions,
        find_user,
        find_channel,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_is_found_by_what_a_workflow_knows() {
        assert_eq!(
            user_path("person@example.com").unwrap(),
            "/api/v4/users/email/person%40example.com"
        );
        assert_eq!(
            user_path("4i8ugdem1j8dtg65zj76hyo44a").unwrap(),
            "/api/v4/users/4i8ugdem1j8dtg65zj76hyo44a"
        );
        assert_eq!(
            user_path(" @approver ").unwrap(),
            "/api/v4/users/username/approver"
        );
        for user in ["", "../admin", "a/b", "Upper Case"] {
            assert!(user_path(user).is_err(), "{user}");
        }
    }

    #[test]
    fn ids_and_names_are_what_a_path_may_hold() {
        assert!(check_id("post id", "6x1jueacyf8658dfry1zthzywa").is_ok());
        for id in [
            "",
            "6x1jueacyf8658dfry1zthzyw",
            "6X1JUEACYF8658DFRY1ZTHZYWA",
            "../../x",
        ] {
            assert!(check_id("post id", id).is_err(), "{id}");
        }
        assert!(check_name("channel name", "town-square").is_ok());
        assert!(check_name("channel name", "a/b").is_err());
    }

    #[test]
    fn a_post_carries_its_attachments_in_its_props() {
        let attachments = vec![json!({"title": "Order #42"})];
        let body = post_body(Some("hi"), Some(&attachments), None);
        assert_eq!(
            Value::Object(body),
            json!({"message": "hi", "props": {"attachments": [{"title": "Order #42"}]}})
        );
        assert_eq!(Value::Object(post_body(None, None, None)), json!({}));
    }

    #[test]
    fn a_thread_reads_oldest_first() {
        let answer = json!({
            "order": ["c", "a", "b"],
            "posts": {
                "a": {"id": "a", "create_at": 1},
                "b": {"id": "b", "create_at": 2},
                "c": {"id": "c", "create_at": 3},
            },
        });
        let posts = ordered_posts(&answer);
        let ids: Vec<&str> = posts
            .iter()
            .map(|post| post["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn the_servers_errors_mean_what_a_workflow_can_act_on() {
        let error = mattermost_error(
            403,
            &json!({"id": "api.context.permissions.app_error", "message": "You do not have the appropriate permissions.", "status_code": 403}),
            None,
        );
        assert_eq!(error.code, "MATTERMOST_PERMISSION_DENIED");
        assert_eq!(
            mattermost_error(401, &Value::Null, None).code,
            "MATTERMOST_INVALID_CREDENTIALS"
        );
        assert_eq!(
            mattermost_error(404, &Value::Null, None).code,
            "MATTERMOST_NOT_FOUND"
        );
        assert_eq!(
            mattermost_error(429, &Value::Null, Some(2)).category,
            "transient"
        );
        assert_eq!(
            mattermost_error(400, &Value::Null, None).code,
            "MATTERMOST_VALIDATION_ERROR"
        );
    }
}
