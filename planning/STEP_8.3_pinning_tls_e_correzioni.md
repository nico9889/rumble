# STEP 8.3 — Correzioni da review architetturale (pinning TLS, pulizia roster, igiene dei segreti, allocazioni percorso voce)

Stato: **fatto** (implementazione + test automatici + `/simplify`; verifica interattiva dal vivo della
nuova finestra di trust del certificato ancora da fare dall'utente — vedi "Verifica dal vivo" in fondo).

Aperto da una review architetturale completa di `rumble`+`librumble` (non da un giro di uso dal vivo),
con una sessione `/grill-me` dedicata per l'unico punto con scelte di design aperte (il pinning TLS) —
indagine nel codice (rumble, `librumble`, e il client Qt originale come riferimento read-only) prima di
ogni domanda, come per STEP 8.1/8.2.

## 1. Pinning/TOFU del certificato TLS (il rilievo più grave della review)

Nessun pinning esisteva: `librumble/crates/mumble-client/src/tls.rs`'s `AcceptAnyServerCert` e la sua
reimplementazione indipendente in `rumble/crates/rumble/src/net/client_cert_tls.rs` accettano
incondizionatamente qualunque certificato server, MITM completo possibile su ogni connessione.
**Verificato contro il client Qt originale prima di decidere il fix**: `ServerHandler::setSslErrors`
(`ServerHandler.cpp:550-593`) confronta il digest SHA-1 del certificato con quello salvato per
host:porta (`Database::getDigest`/`setDigest`); se non combacia, non risolve nulla direttamente — lascia
cadere la connessione, e `MainWindow::serverDisconnected` (`MainWindow.cpp:3709-3761`) mostra poi un
`QMessageBox` che distingue "mai visto prima" da "⚠️ diverso da quello salvato", con l'opzione di
accettare (persistendo il nuovo digest) o rifiutare; se accettato, riconnette (`on_Reconnect_timeout`),
non riprende l'handshake sospeso. Questa scoperta ha risolto da sola la domanda architetturale di fondo
della sessione `/grill-me`: **fail-fast + riconnessione dopo accettazione**, non un handshake sospeso in
attesa — l'originale stesso funziona così.

Decisioni dalla sessione `/grill-me` (in ordine di dipendenza):
- **Storage**: nuovo `net::trust_store::TrustStore` dedicato, file semplice (non Keychain — un digest
  non è un segreto), non un campo su `servers::Favorite` (una connessione anonima/non salvata deve poter
  fare TOFU comunque, come l'originale). Chiave `"host:porta"` **letterale, case-sensitive, non
  normalizzata** — scelta esplicita dell'utente ("rendila più stretta se è più sicura"): fare meno a una
  stringa che può arrivare da input esterno (un link `mumble://` condiviso) è fare meno che possa andare
  storto, ed evita bug di case-folding Unicode.
- **Algoritmo**: **SHA-256** (non SHA-1 come l'originale) + `subtle::ConstantTimeEq` — deviazione
  intenzionale, nessun costo di compatibilità wire/file dato che questo digest non lascia mai la
  macchina locale né dialoga con il file SQLite del client originale.
- **UI**: **finestra dedicata** (`ui::cert_trust`), non l'overlay `AlertDialog` usato per Kick/Ban/Remove
  favorite altrove — trovato leggendo il sorgente vendored di `gpui-component` che `Dialog::render` ha
  una larghezza fissa non responsive, clippata ai bound della finestra ospite, e `RumbleWindow` non ha
  una dimensione minima imposta: una finestra stretta potrebbe tagliare fuori i bottoni Accept/Reject per
  una decisione di sicurezza. Una finestra separata ha una propria dimensione, immune al problema.
  Accordion "Dettagli certificato" comprimibile (aperta di default: no) che riusa la dipendenza
  `x509-parser` già diretta per Subject/Issuer/validità/serial/SAN — solo il certificato leaf, niente
  browser della catena (la decisione di pinning, sia qui che nell'originale, guarda solo il leaf).
  Default/Escape/chiusura finestra = Reject, mirror di `setDefaultButton`/`setEscapeButton` a "No".

**Meccanismo**: `net::bridge::run_connection` controlla il digest subito dopo l'handshake TLS (via
`mumble_client::tls::peer_certificates` — funziona per **entrambi** i percorsi TLS, anonimo e con
identità, dato che producono lo stesso tipo `TlsStream`, quindi non serve un secondo accessor in
`client_cert_tls.rs`), prima di procedere all'handshake Mumble. Su mismatch, emette
`NetEvent::CertificateUntrusted` (porta anche i byte DER grezzi del certificato leaf, non solo il
digest, così la UI può fare il parsing) e abortisce senza toccare l'handshake Mumble. Nuovo
`NetCommand::AcceptCertificateAndConnect` persiste il digest poi riconnette — `ConnectParams`/
`identity::ClientCertificate` hanno guadagnato `PartialEq` così i parametri di retry possono viaggiare
dentro l'evento come dato semplice (evitando un meccanismo a canale dedicato/oneshot, che sarebbe stato
l'unica alternativa e un pattern di concorrenza nuovo per questa sola funzionalità).

## 2. Altre correzioni meccaniche (nessuna sessione di grilling necessaria)

- **`ConnectParams`/`NetCommand`**: `Debug` derivato esponeva `password: Option<String>` in chiaro,
  incoerente con `identity` che redige già la propria chiave — ora `Debug` scritto a mano, redige
  `password` allo stesso modo di `identity::ClientCertificate`.
- **`zeroize`**: `CryptOcb2` (`mumble-crypto`), i buffer nonce/history di `VoiceCryptState`
  (`mumble-client`), e `Identity`/`ClientCertificate::key_der` (`rumble`) si affidavano a `Drop` semplice
  (memoria liberata, non azzerata) nonostante contenessero materiale chiave. `CryptOcb2` risolto
  abilitando la feature `"zeroize"` già offerta da `aes` (nessun codice nuovo — il round-key schedule si
  azzera da solo); `VoiceCryptState` e `Identity`/`ClientCertificate` con `#[derive(zeroize::
  ZeroizeOnDrop)]` mirato (campi non sensibili con `#[zeroize(skip)]`). **Eccezione una tantum,
  approvata esplicitamente dall'utente**, alla regola "librumble non si modifica" per i due file
  `mumble-crypto`/`mumble-client` toccati — non un cambio di policy generale, richiede nuova
  approvazione per casi futuri (vedi la nota nella memoria di progetto `librumble`).
- **`state::roster::apply_channel_remove`**: non ripuliva i figli orfani né gli utenti con `channel_id`
  puntante al canale rimosso. **Verificato contro l'originale prima di decidere il fix** (non solo
  "riassegna al parent" come ipotizzato inizialmente nella review): `UserModel::removeChannel(c,
  onlyIfUnoccupied=true)` (`UserModel.cpp:1510-1550`) rifiuta la rimozione se un utente esiste ovunque
  nel sottoalbero (trattato come violazione di protocollo dal chiamante, che disconnette), e se accetta
  cascata la rimozione a tutti i canali figli (vuoti) del sottoalbero. `apply_channel_remove` ora
  restituisce `bool`: rifiuta (senza toccare nulla) se un utente è ancora nel sottoalbero, altrimenti
  rimuove l'intero sottoalbero in un colpo solo — `main.rs` disconnette su rifiuto, mirror esatto della
  reazione dell'originale invece di patchare silenziosamente lo stato.
- **`push_channel_rows`**: ricorreva un livello di call-stack per profondità di canale, nessun limite —
  riscritta iterativa (stack esplicito), stesso ordine di output della versione ricorsiva. Nuovo test da
  20.000 livelli di profondità a riprova.
- **Buffer di scratch riusabili nel percorso voce**: `decode_opus_payload`/`encode_audio_frame`
  (`librumble`) allocavano un buffer dimensionato al caso peggiore (`MAX_OPUS_FRAME_SAMPLES`/
  `MAX_OPUS_PACKET_BYTES`) e lo azzeravano per intero a ogni pacchetto, anche se un frame reale è
  tipicamente molto più corto — ora riusano un campo di scratch per sessione, azzerando solo la prima
  volta. **Scope ridotto rispetto al rilievo originale** dopo aver verificato che `VoiceCryptState::
  encrypt`/`decrypt` (a differenza dei buffer Opus) allocano già esattamente la dimensione giusta —
  l'unico vero risparmio lì richiederebbe restituire un prestito invece di un `Vec` posseduto, il che
  urta contro un vincolo reale del borrow-checker (`decode_packet` ha bisogno di `&mut self` di nuovo
  subito dopo per `self.decoders`). Presentato il tradeoff all'utente (fix completo più rischioso su
  codice crypto hot-path, per un guadagno marginale — un allocatore moderno gestisce bene alloc/dealloc
  ripetuti della stessa dimensione) — l'utente ha scelto la versione più contenuta.

## `/simplify` (post-implementazione)

4 agenti di review in parallelo (reuse/simplification/efficiency/altitude) sul diff scoped a questo
STEP. Trovati e applicati 3 fix reali (due convergenti indipendentemente su due agenti diversi):
`host`/`port` duplicati come campi separati accanto a `ConnectParams`/`retry` che li portano già
(rimossi, letti da `retry.host`/`retry.port`); `TrustStore` interrogato due volte per lo stesso
host:porta sul percorso di mismatch (`matches()` poi `digest_for()`) — unificato in un solo
`TrustStore::check()`; clone superflui nella chiusura di apertura finestra di `ui::cert_trust` (entrambe
le chiusure sono `FnOnce`, verificato contro la firma reale di `gpui` — il clone di troppo di `retry`
copiava anche byte di chiave privata, ironico dato lo sforzo di zeroize nello stesso diff). Saltati due
suggerimenti non vincolanti (fattorizzare il blocco di controllo certificato in `run_connection` in una
funzione dedicata; una convenzione condivisa per `ZeroizeOnDrop` tra le tre struct che lo usano) — scelte
di stile/design, non fix meccanici.

## Test coverage

437 test totali in `rumble` (da 432), 98 in `librumble` (`mumble-client`+`mumble-crypto`, invariato in
conteggio ma con `zeroize` e i buffer di scratch coperti dai test esistenti). Nuovi test: `TrustStore`
(digest deterministico, host:porta sconosciuto non combacia, accept-poi-combacia, case-sensitivity della
chiave, persistenza tra riaperture); `apply_channel_remove` (cascata su sottoalbero vuoto, rifiuto su
sottoalbero occupato anche con l'utente in un canale discendente, non solo quello nominato direttamente);
`push_channel_rows` a 20.000 livelli di profondità. Clippy pulito (stesso warning preesistente e non
correlato di `CodeBlock`, invariato da ogni STEP precedente).

## Verifica dal vivo

Build/test/clippy puliti nel devcontainer. **Non verificato interattivamente in questa sessione** — il
display forwardato dal devcontainer è la sessione desktop reale dell'utente, non un display di test
isolato, e non c'è alcun tool di screenshot/input disponibile in questa sessione per guidarla alla cieca;
chiesto esplicitamente all'utente, che ha scelto di testare da sé sul binario appena buildato
(`target/debug/rumble` + `run-with-certificate.sh` aggiornati). Da confermare dal vivo:
- La finestra "Untrusted certificate"/"Certificate changed" appare al primo connect verso un host:porta
  mai visto, con Accept/Reject e l'accordion "Certificate details" espandibile.
- Accept persiste e la connessione successiva allo stesso server non richiede più conferma.
- Reject lascia l'app disconnessa senza crash.
- Un secondo tentativo con lo stesso host:porta ma certificato diverso (difficile da simulare senza un
  secondo server/proxy) mostra la variante "changed" con entrambi i digest.
