//! TLS certificate trust prompt (PLAN.md STEP 8.3, texts of STEP 9.10), shown when
//! `net::NetEvent::CertificateUntrusted` fires — a certificate that could not be verified (no pin stored) or
//! that differs from the pinned one. Mirrors the original client's own reaction, verified against source
//! (`ServerHandler::setSslErrors`/`MainWindow::serverDisconnected`,
//! `ServerHandler.cpp:550-593`/`MainWindow.cpp:3709-3761`): by the time this shows, the connection
//! attempt has already failed (the TLS verifier of `net::bridge::run_connection` refused the certificate
//! inside the handshake, before any Mumble message) — this is a fail-fast +
//! reconnect-after-accept design, not a paused-in-place handshake the original doesn't have either
//! (it reconnects via its own `on_Reconnect_timeout` after `Database::setDigest`, it doesn't resume
//! the stalled connection).
//!
//! **A dedicated window, not an in-window `AlertDialog` overlay** (STEP 8.3's `/grill-me` session): an
//! `AlertDialog` is scoped to whichever `Window`/`Root` it's opened on and clipped to that window's own
//! bounds (`gpui_component::dialog::Dialog::render`, vendored source read directly) — `RumbleWindow`
//! has no enforced minimum size, so a narrow window could clip the Accept/Reject buttons off the edge
//! entirely, a real risk for a security decision the user must be able to act on. A separate window
//! has its own fixed size, independent of any other window's — no such risk, and closer to the
//! original's own `QMessageBox`, itself a separate top-level window.
//!
//! **Accept/Reject default posture**: Escape and the window's own close button both behave like
//! Reject (nothing persisted, nothing retried) — mirrors `QMessageBox::setDefaultButton`/
//! `setEscapeButton` both set to "No" in the original. Accept is the only path that changes the pin store
//! or reconnects: it stores the presented pin, or, when a pinned server's new certificate is publicly valid,
//! removes the pin (WP-R03 §1.7.3, D-2 (E)).
//!
//! **Texts (STEP 9.10, D-8 (A))**: first use says the certificate "could not be verified" plus a reason
//! line ([`reason_sentence`]); "Certificate changed" keeps its text and, for a new certificate that appears
//! to be publicly valid, adds the warning of WP-R03 §1.7.3. "Appears": the refused certificate is only what the
//! peer sent, its key unproven (the handshake stopped at the certificate), so the text claims no more.
//!
//! **Certificate details**: a collapsed-by-default `Accordion` section (STEP 8.3's `/grill-me`
//! session) showing the presented leaf certificate's Subject/Issuer/validity/serial/SAN — mirroring
//! the original's separate `ViewCert` dialog, just inline instead of a second window, and limited to
//! the leaf certificate only (no chain browser): the pinning decision — both here and in the
//! original — only ever looks at the leaf certificate, so a selectable chain list would show
//! information that doesn't affect what the user is actually being asked to decide.

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, size, App, Bounds, Context, FontWeight, IntoElement, Render, Window, WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};
use gpui_component::accordion::Accordion;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Root, TitleBar};

use mumble_client::tls::{CertificatePin, PinAlgorithm};

use crate::net::{ConnectParams, NetworkBridge, TrustDecision, UntrustedReason};

// Taller than STEP 8.3's 440 px for the reason line and the "publicly valid" paragraph.
const WINDOW_SIZE: gpui::Size<gpui::Pixels> = size(px(480.0), px(520.0));

/// Opens the trust prompt for one `NetEvent::CertificateUntrusted` occurrence. Always a fresh window,
/// never a reused singleton (unlike `ui::server_list`/`ui::settings`): `NetworkBridge` only ever has
/// one connection attempt in flight at a time, so there is never a second, concurrent prompt to
/// coalesce with.
pub fn open(net_bridge: Rc<NetworkBridge>, prompt: CertificatePrompt, cx: &mut App) {
    let bounds = Bounds::centered(None, WINDOW_SIZE, cx);
    // Detached: dropping the task would cancel the opening, and the user would never see the prompt.
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitleBar::title_bar_options()),
            window_decorations: Some(WindowDecorations::Client),
            // A focused, modal-feeling security decision — same rationale as `ui::audio_wizard`'s own
            // choice, see that module's "Window kind" note.
            kind: WindowKind::Dialog,
            is_resizable: false,
            ..Default::default()
        },
        // A call-once builder (confirmed against `gpui`'s own `open_window`/`Context::new` signatures,
        // both `FnOnce`) — every captured value is moved straight in, no `.clone()`s to spare a value
        // that's never used again afterward (`presented_cert_der`/`retry` in particular: cloning
        // `retry` would clone a `ConnectParams` that can embed `ClientCertificate::key_der`, an
        // unnecessary extra copy of private-key bytes sitting in memory).
        move |window, cx| {
            let view = cx.new(|cx| CertTrustWindow::new(net_bridge, prompt, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    )
    .detach_and_log_err(cx);
}

/// The content of one `NetEvent::CertificateUntrusted` (see that variant for the fields).
pub struct CertificatePrompt {
    pub presented_cert_der: Vec<u8>,
    pub presented_pin: CertificatePin,
    pub previous_pin: Option<CertificatePin>,
    pub reason: Option<UntrustedReason>,
    pub presented_is_valid: bool,
    pub retry: ConnectParams,
}

struct CertTrustWindow {
    net_bridge: Rc<NetworkBridge>,
    presented_pin: CertificatePin,
    previous_pin: Option<CertificatePin>,
    reason: Option<UntrustedReason>,
    presented_is_valid: bool,
    /// Also this prompt's `host`/`port` (`retry.host`/`retry.port`) — not repeated as separate fields.
    retry: ConnectParams,
    /// Parsed once at construction (the certificate itself never changes for the lifetime of this
    /// one-shot window) — a list of (label, value) rows for the "Certificate details" accordion body.
    details: Vec<(String, String)>,
    details_open: bool,
    /// UX-03: closing this window any other way than Trust (Esc, the close button) also ends the
    /// "waiting for the certificate decision" status.
    _release: gpui::Subscription,
}

impl CertTrustWindow {
    fn new(
        net_bridge: Rc<NetworkBridge>,
        prompt: CertificatePrompt,
        cx: &mut Context<Self>,
    ) -> Self {
        let CertificatePrompt {
            presented_cert_der,
            presented_pin,
            previous_pin,
            reason,
            presented_is_valid,
            retry,
        } = prompt;
        let mut details = describe_certificate(&presented_cert_der);
        // R3-05: rustls's technical text only here, never in the reason line.
        if let Some(UntrustedReason::Unverifiable { detail }) = &reason {
            details.push(("Verification error".to_string(), detail.clone()));
        }
        let release = cx.on_release(|_, cx| {
            if crate::ui::connection_status::current(cx).phase == crate::ui::connection_status::Phase::AwaitingTrust {
                crate::ui::connection_status::cancel(cx);
            }
        });
        Self {
            net_bridge,
            presented_pin,
            previous_pin,
            reason,
            presented_is_valid,
            retry,
            details,
            details_open: false,
            _release: release,
        }
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // WP-R03 §1.7.3: a pinned server's new certificate that appears to be publicly valid needs no pin. The
        // decision carries the pin shown as stored; the store changes only after the next handshake has proven
        // the server's key, and only if that pin is still stored (`net::TrustDecision`).
        let decision = match (self.presented_is_valid, &self.previous_pin) {
            (true, Some(previous)) => TrustDecision::RemovePin {
                previous: previous.clone(),
            },
            _ => TrustDecision::StorePin {
                pin: self.presented_pin.clone(),
                previous: self.previous_pin.clone(),
            },
        };
        self.net_bridge
            .accept_certificate_and_connect(decision, self.retry.clone());
        // UX-03 (STEP 9.5): the retry is a new attempt for the same target (its label was recorded when
        // Connect was clicked; `host:port` if this attempt somehow had none).
        let target = crate::ui::connection_status::current(cx).target.unwrap_or_else(|| crate::ui::connection_status::ConnectTarget {
            label: format!("{}:{}", self.retry.host, self.retry.port),
            favorite_id: None,
        });
        crate::ui::connection_status::begin_connecting(target, cx);
        window.remove_window();
    }

    fn reject(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::ui::connection_status::cancel(cx);
        window.remove_window();
    }
}

impl Render for CertTrustWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let texts = PromptTexts::new(
            &self.retry.host,
            self.retry.port,
            self.previous_pin.is_some(),
            self.reason.as_ref(),
            self.presented_is_valid,
        );
        let PromptTexts {
            headline,
            body,
            reason_line,
            valid_warning,
        } = texts;

        v_flex()
            .size_full()
            .child(TitleBar::new().child(div().text_sm().child(headline.clone())))
            .child(
                v_flex()
                    .flex_1()
                    .overflow_hidden()
                    .p_4()
                    .gap_3()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_start()
                            .child(Icon::new(IconName::TriangleAlert).text_color(cx.theme().danger).mt_0p5())
                            .child(
                                // Each sentence is its own full-width block, and the column may shrink below
                                // its longest line (`min_w_0`): without both, a flex column sizes itself to the
                                // unwrapped text and the sentences run off the window's right edge.
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .text_sm()
                                    .child(div().w_full().child(body))
                                    .when_some(reason_line, |this, line| this.child(div().w_full().child(line)))
                                    .when_some(valid_warning, |this, warning| {
                                        this.child(
                                            div().w_full().font_weight(FontWeight::MEDIUM).child(warning),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .when_some(self.previous_pin.as_ref(), |this, previous| {
                                this.child(format!(
                                    "Previously trusted digest ({}):\n{}",
                                    algorithm_label(previous),
                                    format_digest(previous.digest())
                                ))
                            })
                            .child(format!(
                                "Presented digest ({}):\n{}",
                                algorithm_label(&self.presented_pin),
                                format_digest(self.presented_pin.digest())
                            )),
                    )
                    .child(
                        div().flex_1().overflow_hidden().child(
                            Accordion::new("cert-details").item(|item| {
                                item.title("Certificate details").open(self.details_open).child(
                                    v_flex()
                                        .gap_1()
                                        .text_xs()
                                        .children(self.details.iter().map(|(label, value)| {
                                            // The value takes the rest of the row and wraps (a long subject or
                                            // verification error must not widen the window's content).
                                            h_flex()
                                                .w_full()
                                                .gap_2()
                                                .items_start()
                                                .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(format!("{label}:")))
                                                .child(div().flex_1().min_w_0().text_color(cx.theme().muted_foreground).child(value.clone()))
                                        })),
                                )
                            }).on_toggle_click(cx.listener(|this, open_ixs: &[usize], _window, cx| {
                                this.details_open = !open_ixs.is_empty();
                                cx.notify();
                            })),
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_end()
                            .child(Button::new("cert-reject").label("Reject").on_click(cx.listener(|this, _, window, cx| this.reject(window, cx))))
                            .child(
                                Button::new("cert-accept")
                                    .label("Accept")
                                    .danger()
                                    .on_click(cx.listener(|this, _, window, cx| this.accept(window, cx))),
                            ),
                    ),
            )
    }
}

/// The prompt's sentences, decided apart from rendering so they can be tested.
#[derive(Debug, PartialEq, Eq)]
struct PromptTexts {
    headline: String,
    body: String,
    /// "Why it could not be verified: …" (none for a pinned server: the headline says it).
    reason_line: Option<String>,
    /// The warning for a pinned server's new, publicly valid certificate.
    valid_warning: Option<String>,
}

impl PromptTexts {
    fn new(
        host: &str,
        port: u16,
        changed: bool,
        reason: Option<&UntrustedReason>,
        presented_is_valid: bool,
    ) -> Self {
        // The two wordings the original distinguishes (`MainWindow.cpp:3720-3727`): a stored pin that no
        // longer matches gets the strongly-worded warning with both digests shown; a certificate that could
        // not be verified, with no pin stored, gets the milder "review before trusting" framing (D-8 (A)).
        let (headline, body) = if changed {
            (
                "Certificate changed".to_string(),
                format!("The server at {host}:{port} presented a certificate different from the one you previously trusted."),
            )
        } else {
            (
                "Untrusted certificate".to_string(),
                format!("The server at {host}:{port} presented a certificate that could not be verified. Review it below before trusting it."),
            )
        };
        let reason_line = reason
            .map(|reason| format!("Why it could not be verified: {}.", reason_sentence(reason)));
        let valid_warning = (changed && presented_is_valid).then(|| {
            format!(
                "The new certificate appears to be issued for {host} by an authority this computer trusts; this is checked when connecting. This is normal if the server's operator moved to a public certificate; it is also what someone who took over the server's name would present. Accept only if you expected the change."
            )
        });
        Self {
            headline,
            body,
            reason_line,
            valid_warning,
        }
    }
}

/// The sentence of WP-R03 §1.7.3's reason table, completing "Why it could not be verified: …".
fn reason_sentence(reason: &UntrustedReason) -> String {
    match reason {
        UntrustedReason::UnknownIssuer => {
            "it is not signed by an authority this computer trusts (for example, it is self-signed)"
                .to_string()
        }
        UntrustedReason::Expired => "it has expired".to_string(),
        UntrustedReason::NotValidYet => {
            "it is not valid yet (check this computer's clock)".to_string()
        }
        UntrustedReason::NotValidForName { name } => {
            format!("it was issued for another name than {name}")
        }
        UntrustedReason::NotForServers => "it is not meant for servers".to_string(),
        UntrustedReason::Revoked => "it has been revoked".to_string(),
        UntrustedReason::NoTrustedAuthorities => {
            "this computer has no trusted certificate authorities configured".to_string()
        }
        UntrustedReason::Unverifiable { .. } => {
            "it could not be verified (see the certificate details)".to_string()
        }
    }
}

/// Uppercase, colon-separated hex — the original client's own `ViewCert::prettifyDigest` formatting
/// (`ViewCert.cpp:89-97`), applied to a SHA-256 digest instead of a SHA-1 one. Display only: the trust
/// file stores 64 lower-case hex digits (`net::trust_store`).
fn format_digest(digest: &[u8]) -> String {
    digest
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// The name of a pin's algorithm as people write it ("SHA-256").
fn algorithm_label(pin: &CertificatePin) -> &'static str {
    match pin.algorithm() {
        PinAlgorithm::Sha256 => "SHA-256",
        // `PinAlgorithm` is `#[non_exhaustive]`; a future algorithm shows its text-form name.
        other => other.name(),
    }
}

/// (label, value) rows for the "Certificate details" accordion body — parsed once from the leaf
/// certificate's raw DER bytes. Never a hard error on a parse failure: this is read-only display, not
/// a re-verification of the TLS layer's own trust decision, so a single explanatory row stands in for
/// whatever couldn't be parsed rather than failing the whole window.
fn describe_certificate(der: &[u8]) -> Vec<(String, String)> {
    let Ok((_, cert)) = x509_parser::parse_x509_certificate(der) else {
        return vec![("Certificate".to_string(), "Could not be parsed".to_string())];
    };

    let mut rows = vec![
        ("Subject".to_string(), cert.subject().to_string()),
        ("Issuer".to_string(), cert.issuer().to_string()),
        ("Valid from".to_string(), cert.validity().not_before.to_string()),
        ("Valid to".to_string(), cert.validity().not_after.to_string()),
        ("Serial".to_string(), cert.raw_serial_as_string()),
    ];

    if let Ok(Some(san)) = cert.subject_alternative_name() {
        let names: Vec<String> = san
            .value
            .general_names
            .iter()
            .filter_map(|name| match name {
                x509_parser::extensions::GeneralName::DNSName(n) => Some(format!("DNS: {n}")),
                x509_parser::extensions::GeneralName::RFC822Name(n) => Some(format!("Email: {n}")),
                _ => None,
            })
            .collect();
        if !names.is_empty() {
            rows.push(("Subject Alternative Names".to_string(), names.join(", ")));
        }
    }

    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_use_prompt_says_the_certificate_could_not_be_verified_and_why() {
        let texts = PromptTexts::new(
            "example.org",
            64738,
            false,
            Some(&UntrustedReason::UnknownIssuer),
            false,
        );
        assert_eq!(texts.headline, "Untrusted certificate");
        assert_eq!(
            texts.body,
            "The server at example.org:64738 presented a certificate that could not be verified. Review it below before trusting it."
        );
        assert_eq!(
            texts.reason_line.as_deref(),
            Some("Why it could not be verified: it is not signed by an authority this computer trusts (for example, it is self-signed).")
        );
        assert_eq!(texts.valid_warning, None);
    }

    #[test]
    fn a_changed_certificate_keeps_its_text_and_warns_when_the_new_one_is_publicly_valid() {
        let plain = PromptTexts::new("example.org", 64738, true, None, false);
        assert_eq!(plain.headline, "Certificate changed");
        assert_eq!(plain.body, "The server at example.org:64738 presented a certificate different from the one you previously trusted.");
        assert_eq!((plain.reason_line, plain.valid_warning), (None, None));

        let valid = PromptTexts::new("example.org", 64738, true, None, true);
        assert_eq!(valid.headline, "Certificate changed");
        assert!(valid.valid_warning.unwrap().starts_with(
            "The new certificate appears to be issued for example.org by an authority this computer trusts; this is checked when connecting."
        ));
    }

    #[test]
    fn every_reason_is_a_sentence_and_the_technical_text_stays_in_the_details() {
        let other = UntrustedReason::Unverifiable {
            detail: "invalid peer certificate: Other(CaUsedAsEndEntity)".into(),
        };
        assert_eq!(
            reason_sentence(&other),
            "it could not be verified (see the certificate details)"
        );
        assert_eq!(reason_sentence(&UntrustedReason::Expired), "it has expired");
        assert_eq!(
            reason_sentence(&UntrustedReason::NotValidForName {
                name: "localhost".into()
            }),
            "it was issued for another name than localhost"
        );
        assert_eq!(
            reason_sentence(&UntrustedReason::NoTrustedAuthorities),
            "this computer has no trusted certificate authorities configured"
        );
    }

    #[test]
    fn digests_are_shown_upper_case_and_colon_separated() {
        assert_eq!(format_digest(&[0x0a, 0xff, 0x10]), "0A:FF:10");
    }
}
