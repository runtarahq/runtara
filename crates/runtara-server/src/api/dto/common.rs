//! DTOs shared across multiple handler modules.
//!
//! Most endpoint-specific request/response types live next to the handler
//! they serve. This module is for the small set of envelopes that
//! genuinely cross several modules — currently just `ErrorResponse` and
//! `ApiResponse<T>`. If a struct only has one caller, prefer keeping it
//! in that caller's module.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Standard error response used across all endpoints
#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorResponse {
    pub success: bool,
    pub error: String,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ErrorResponse {
    pub fn new(error: impl Into<String>) -> Self {
        let code = error.into();
        Self {
            success: false,
            error: code.clone(),
            code: code.clone(),
            message: Some(code),
        }
    }

    pub fn with_message(error: impl Into<String>, message: impl Into<String>) -> Self {
        let code = error.into();
        Self {
            success: false,
            error: code.clone(),
            code,
            message: Some(message.into()),
        }
    }

    pub fn with_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::with_message(code, message)
    }
}

/// Generic API response wrapper
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ApiResponse<T> {
    pub success: bool,
    pub message: String,
    pub data: T,
}

impl<T> ApiResponse<T> {
    pub fn success(data: T) -> Self {
        Self {
            success: true,
            message: "Success".to_string(),
            data,
        }
    }

    pub fn success_with_message(message: impl Into<String>, data: T) -> Self {
        Self {
            success: true,
            message: message.into(),
            data,
        }
    }

    pub fn error(message: impl Into<String>, data: T) -> Self {
        Self {
            success: false,
            message: message.into(),
            data,
        }
    }
}

/// Paginated envelope shared across R2 summary views (`GET /connections?view=summary`,
/// `GET /object-model/schemas?view=summary`, `GET /workflows?view=summary`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub content: Vec<T>,
    pub number: u32,
    pub size: u32,
    pub total_elements: u64,
    pub total_pages: u32,
    pub first: bool,
    pub last: bool,
    pub number_of_elements: usize,
}

impl<T> Page<T> {
    pub fn paginate(mut items: Vec<T>, page: Option<u32>, size: Option<u32>) -> Self {
        let size = size.unwrap_or(50).clamp(1, 200);
        let number = page.unwrap_or(0);
        let total_elements = items.len() as u64;
        let total_pages = if total_elements == 0 {
            0
        } else {
            total_elements.div_ceil(u64::from(size)) as u32
        };
        let start = (number as usize).saturating_mul(size as usize);
        let content = if start >= items.len() {
            Vec::new()
        } else {
            let end = start.saturating_add(size as usize).min(items.len());
            items.drain(start..end).collect()
        };
        let number_of_elements = content.len();
        let first = number == 0;
        let last = total_pages == 0 || number.saturating_add(1) >= total_pages;
        Self {
            content,
            number,
            size,
            total_elements,
            total_pages,
            first,
            last,
            number_of_elements,
        }
    }

    pub fn from_slice(content: Vec<T>, number: u32, size: u32, total_elements: u64) -> Self {
        let size = size.clamp(1, 200);
        let total_pages = if total_elements == 0 {
            0
        } else {
            total_elements.div_ceil(u64::from(size)) as u32
        };
        let number_of_elements = content.len();
        let first = number == 0;
        let last = total_pages == 0 || number.saturating_add(1) >= total_pages;
        Self {
            content,
            number,
            size,
            total_elements,
            total_pages,
            first,
            last,
            number_of_elements,
        }
    }
}
