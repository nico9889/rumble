//! The root certificates for the "publicly valid" half of the server-certificate rule (STEP 9.10, WP-R03
//! §1.7.6, owner decision D-1 (A)): the operating system's store, read with `rustls-native-certs`, as upstream
//! uses the system's CA certificates.
//!
//! Loaded once per process, on the network runtime's blocking pool, the first time a connection needs it. A CA
//! installed while rumble runs is seen after a restart; a failed or partial load is kept until restart too. A
//! partial store is used as it is: it fails safe, because a public server whose root is missing reaches the
//! prompt, and a pin accepted there is removed at the first connection with complete roots.
//!
//! `SSL_CERT_FILE`/`SSL_CERT_DIR`, when either is set, replace the OS store on every OS (that is
//! `rustls-native-certs`' rule; Git for Windows and conda shells set them). One `info` line names the source and
//! the counts. An empty store is `None`: every server without a pin is then refused and the prompt says that this
//! computer has no trusted certificate authorities configured.

use std::sync::{Arc, OnceLock};

use rustls::pki_types::CertificateDer;
use rustls::RootCertStore;

static PROCESS_ROOTS: OnceLock<Option<Arc<RootCertStore>>> = OnceLock::new();

/// The process's root store, loaded on the first call (see the module doc). `None` when it is empty.
pub async fn process_roots() -> Option<Arc<RootCertStore>> {
    if let Some(roots) = PROCESS_ROOTS.get() {
        return roots.clone();
    }
    let loaded = match tokio::task::spawn_blocking(load_native_roots).await {
        Ok(roots) => roots,
        Err(e) => {
            tracing::warn!("loading the system's root certificates failed: {e}");
            None
        }
    };
    // Only one connection runs at a time, so two loads racing here is unlikely; the first one stored wins.
    PROCESS_ROOTS.get_or_init(|| loaded).clone()
}

/// Reads the OS store (or the environment's override) and logs the source and the counts.
fn load_native_roots() -> Option<Arc<RootCertStore>> {
    let source = native_source(
        std::env::var_os("SSL_CERT_FILE").is_some(),
        std::env::var_os("SSL_CERT_DIR").is_some(),
    );
    let result = rustls_native_certs::load_native_certs();
    for error in &result.errors {
        tracing::warn!("root certificate store ({source}): {error}");
    }
    let errors = result.errors.len();
    let found = result.certs.len();
    let (roots, added, ignored) = root_store_from(result.certs);
    tracing::info!(
        "root certificates for server verification: {added} loaded from {source} ({found} found, {ignored} refused, {errors} load errors){}",
        if roots.is_none() { "; none usable, so every server without a pin will ask" } else { "" }
    );
    roots
}

/// Which store `load_native_certs` reads, for the log line.
fn native_source(cert_file_set: bool, cert_dir_set: bool) -> &'static str {
    if cert_file_set || cert_dir_set {
        "SSL_CERT_FILE/SSL_CERT_DIR (they replace the operating system's store)"
    } else {
        "the operating system's store"
    }
}

/// The certificates rustls can use as roots, with the numbers added and refused; `None` when none is usable.
fn root_store_from(
    certs: Vec<CertificateDer<'static>>,
) -> (Option<Arc<RootCertStore>>, usize, usize) {
    let mut store = RootCertStore::empty();
    let (added, ignored) = store.add_parsable_certificates(certs);
    let roots = (!store.is_empty()).then(|| Arc::new(store));
    (roots, added, ignored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_or_unusable_store_is_none() {
        assert!(root_store_from(Vec::new()).0.is_none());
        let (roots, added, ignored) =
            root_store_from(vec![CertificateDer::from(b"not a certificate".to_vec())]);
        assert!(roots.is_none());
        assert_eq!((added, ignored), (0, 1));
    }

    #[test]
    fn a_ca_certificate_is_a_root_and_garbage_is_counted_as_refused() {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = params.self_signed(&key).unwrap();
        let (roots, added, ignored) = root_store_from(vec![
            ca.der().clone(),
            CertificateDer::from(b"garbage".to_vec()),
        ]);
        assert_eq!(roots.map(|r| r.len()), Some(1));
        assert_eq!((added, ignored), (1, 1));
    }

    #[test]
    fn the_log_names_the_environment_override() {
        assert_eq!(native_source(false, false), "the operating system's store");
        assert!(native_source(true, false).starts_with("SSL_CERT_FILE"));
        assert!(native_source(false, true).starts_with("SSL_CERT_FILE"));
    }
}
