// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The OAuth callback on this machine: where the provider sends the browser
//! back with the code. One request is taken, its query read, and the browser
//! told to go back to the terminal.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The redirect URI for a callback on `port`.
pub fn redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}/callback")
}

/// Waits up to `wait` for the provider to send the browser to `listener`,
/// and gives back the callback's query. Requests for anything but
/// `/callback` (a browser's favicon) are answered 404 and not taken.
pub async fn receive(listener: TcpListener, wait: Duration) -> Result<HashMap<String, String>> {
    tokio::time::timeout(wait, async {
        loop {
            let (mut socket, _) = listener.accept().await?;
            let mut read = Vec::new();
            let mut buffer = [0_u8; 4096];
            while !read.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => read.extend_from_slice(&buffer[..n]),
                }
                if read.len() > 64 * 1024 {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&read);
            let target = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or_default()
                .to_owned();
            let Some(query) = target.strip_prefix("/callback") else {
                let _ = socket
                    .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                continue;
            };
            let query = query.strip_prefix('?').unwrap_or_default();
            let params: HashMap<String, String> = query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .filter_map(|pair| {
                    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                    Some((decode(name)?, decode(value)?))
                })
                .collect();
            let body = if params.contains_key("error") {
                "The provider refused the authorization. Go back to the terminal."
            } else {
                "Authorized. You can close this tab and go back to the terminal."
            };
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
            return Ok::<_, anyhow::Error>(params);
        }
    })
    .await
    .context("no callback came")?
}

/// Percent-decodes `text`, `+` as a space.
fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = text.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Checks that `params` came back for the flow `state` started, with a code.
pub fn code<'a>(params: &'a HashMap<String, String>, state: &str) -> Result<&'a str> {
    if let Some(error) = params.get("error") {
        let description = params.get("error_description").map_or("", String::as_str);
        bail!("the provider refused: {error} {description}");
    }
    if params.get("state").map(String::as_str) != Some(state) {
        bail!("the callback's state is not the flow's");
    }
    params
        .get("code")
        .map(String::as_str)
        .context("the callback has no code")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_query_is_decoded() {
        assert_eq!(super::decode("a%20b+c%2Fd").as_deref(), Some("a b c/d"));
        assert_eq!(super::decode("bad%2"), None);
    }
}
