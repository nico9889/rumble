# STEP 5.4 — Diagnosi connessione: password, log di debug, motivo di disconnessione visibile

Stato: **fatto**.

Aperto da due domande dirette dell'utente ("è supportata `RUMBLE_AUTO_CONNECT_PASSWORD`?", "esiste una
variabile per il log di debug? il collegamento con password non sembra andare"), diventate un'indagine
vera e propria con un bug reale trovato e corretto.

## Diagnosi

`RUMBLE_AUTO_CONNECT_PASSWORD` **era già supportata**: `main.rs` la legge e la passa fino a
`handshake::Credentials.password`, inviata sul campo `Authenticate.password` del wire protocol (un solo
campo copre sia password utente sia password server — è il server a decidere quale `RejectType`
applicare in caso di rifiuto). Nessun log di debug esisteva invece: `rumble` non inizializzava alcun
subscriber `tracing`, e `net::bridge.rs` non aveva una sola riga di logging.

Investigando `librumble` (agente dedicato, sessione isolata) per capire cosa succede quando il server
rifiuta l'handshake: `Connection::from_stream` propaga `HandshakeError::Rejected(Reject)` — `Reject`
porta sia un `type: Option<RejectType>` (con varianti `WrongUserPw`/`WrongServerPw`/`InvalidUsername`/
ecc.) sia un `reason: Option<String>` testuale — quindi l'informazione **arriva** fino a `rumble`. Il
problema erano due bug composti, non uno:

1. `HandshakeError`'s `Display` usa `{reject:?}` (Debug grezzo di Rust), producendo qualcosa come
   `Reject { r#type: Some(WrongServerPw), reason: Some("Invalid server password") }` — tecnicamente
   corretto ma non un messaggio per un utente.
2. **Anche quella stringa grezza non arrivava mai da nessuna parte**: `main.rs`'s
   `NetEvent::ServerDisconnected { .. }` scartava `reason` con un pattern `{ .. }` — l'utente sentiva
   solo il suono di disconnessione, indistinguibile da qualunque altro motivo di fine connessione.

Confermato dal vivo (non solo dedotto dal codice): con `RUST_LOG=rumble=debug` e un tentativo di
connessione anonima reale al server di test reale, il log ha mostrato
`Reject { r#type: Some(WrongServerPw), reason: Some("Invalid server password") }` — quel server di test
ora richiede evidentemente una password server per connettersi, cosa che prima di questo STEP non aveva
modo di essere comunicata all'utente in alcun modo.

## Cosa è stato implementato

### `net::bridge::describe_handshake_error`
Porta lo `switch` di `MainWindow::msgReject` (`mumble/src/mumble/Messages.cpp`) — `InvalidUsername`,
`UsernameInUse`, `WrongUserPw`, `WrongServerPw`, `AuthenticatorFail` hanno testo curato; ogni altro caso
(un `RejectType` che l'originale stesso non special-casa, o un `HandshakeError` non-`Rejected`) ricade sul
campo `reason` del server o sul messaggio generico, come il ramo `default:` dell'originale. Usata al posto
di `e.to_string()` nel punto in cui `run_connection` gestisce il fallimento dell'handshake. 5 nuovi test:
i tre casi curati più i due fallback (reason del server presente/assente).

### `main.rs`: `NetEvent::ServerDisconnected.reason` ora arriva in chat
Il pattern `{ .. }` che scartava `reason` è diventato `{ reason }`, con `push_system_message(reason)` sul
log chat quando presente — stesso trattamento già dato a `PermissionDenied` nel fix post-STEP-5. Senza
questo, la stringa curata sopra sarebbe comunque rimasta invisibile: il bug era in *due* punti, non uno
solo, e la correzione di uno solo dei due non sarebbe bastata.

### Log di debug via `RUST_LOG`
`tracing_subscriber::fmt()` inizializzato come prima riga di `main()`, filtro da `RUST_LOG`
(default `warn` se non impostata) — sintassi standard di `tracing_subscriber::EnvFilter`
(`RUST_LOG=rumble=debug` per il solo crate applicativo, `RUST_LOG=debug` per includere le dipendenze).
`net::bridge.rs` guadagna alcune righe `tracing::debug!`/`tracing::warn!` nei punti chiave del ciclo di
vita della connessione (avvio, TCP stabilito, TLS stabilito, esito handshake, motivo di disconnessione) —
non instrumentazione esaustiva, solo i passaggi utili per capire *dove* si ferma un tentativo di
connessione. Verificato dal vivo (vedi sopra): l'output compare esattamente nei punti attesi.

## Copertura test

`cargo test --package rumble` (devcontainer): **135 test**, tutti passanti. Nuovi:
`net::bridge::tests::{wrong_server_password_produces_a_recognizable_message,
wrong_user_password_or_certificate_produces_a_recognizable_message,
username_in_use_produces_a_recognizable_message,
unrecognized_reject_type_falls_back_to_the_servers_own_reason,
unrecognized_reject_type_with_no_reason_falls_back_to_a_generic_message}`.

`cargo clippy --package rumble --all-targets`: un solo warning, lo stesso già noto — nessun nuovo
warning.

`cargo build --package rumble`: pulito. Verificato dal vivo nel devcontainer con `RUST_LOG=rumble=debug`
e un tentativo di connessione anonima reale contro il server di test reale — traccia di debug completa fino al
`WARN` di rifiuto, con lo stesso `RejectType` (`WrongServerPw`) coperto da un test unitario dedicato.

**Non verificato dal vivo end-to-end**: non avendo una password server valida per il server di test reale a
disposizione, non ho potuto osservare il messaggio *curato* ("Server connection rejected: Wrong
password.") comparire fisicamente nel log della chat durante un run reale — la copertura per questo
pezzo si ferma al test unitario di `describe_handshake_error` più la conferma via log di debug che il
`RejectType` reale (`WrongServerPw`) corrisponde esattamente al caso testato, e alla semplicità del
collegamento in `main.rs` (identico, per struttura, al trattamento già in produzione di
`PermissionDenied`).

## Note aperte per gli step successivi

- Nessuna scoperta finora suggerisce che serva altro lavoro sul percorso password stesso — il problema
  era interamente di visibilità/diagnosi, non di trasporto del dato sul wire.
- Il server di test reale sembra ora richiedere una password server per la connessione anonima di verifica finora
  usata nei run manuali di STEP precedenti — da tenere a mente per i prossimi test dal vivo contro quel
  server (serve `RUMBLE_AUTO_CONNECT_PASSWORD`/`RUMBLE_PASSWORD` con lo script di lancio).
