//! Chat/log text pipeline (PLAN.md STEP 5): a sanitized, HTML-agnostic AST (`model`) that both the
//! receive-side sanitizer (`sanitize`) and the compose-side Markdown/plain engines (`compose`) target,
//! so `ui::chat` never touches untrusted or hand-built markup directly.
//!
//! `compose::markdown_to_html`/`compose::plain_to_html` still produce an HTML *string* — that's the wire
//! format `TextMessage.message` carries, matching the original client and every other Mumble-ecosystem
//! client. Rendering our own just-sent message locally means running that same string back through
//! `sanitize`, exactly as if it had arrived from the network — one rendering path, not two.

pub(crate) mod animation;
pub mod compose;
mod escape;
pub(crate) mod fit_image;
pub mod markdown;
pub(crate) mod markdown_edit;
pub(crate) mod suggestions;
pub mod model;
pub(crate) mod rich_text;
pub mod sanitize;

pub use compose::plain_to_html;
pub use markdown::markdown_to_html;
pub use model::{Block, Document, Image, Inline, List, TextRun};
pub use sanitize::sanitize;
