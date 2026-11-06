# STEP 3 — Identità e certificati

Stato: **fatto** (backend; nessuna UI — vedi "Note aperte").

## Decisioni di design (sessione di chat prima dell'implementazione)

`PLAN.md` descriveva questo STEP in una riga sola ("Generazione/storage/
import di certificati self-signed, gestione identità multiple"), senza le
scelte concrete che gli STEP 4/5/6 già avevano. Prima di scrivere codice
sono state prese tre decisioni esplicite con l'utente (oltre alla richiesta,
arrivata a metà conversazione, di un layer di retrocompatibilità di lettura
con il client Mumble ufficiale):

1. **Scope dell'import dal client ufficiale**: solo il file di backup
   `MumbleAutomaticCertificateBackup.p12`, su tutte le piattaforme — non le
   `QSettings` (INI su Linux, registro su Windows, plist su macOS: tre
   meccanismi diversi, non "una cartella"). Compromesso consapevole: la
   maggior parte delle installazioni Mumble funzionanti ha l'identità solo
   nelle `QSettings` e non ha mai scritto questo file di backup — l'import
   da `QSettings`/registro/plist resta un gap noto, vedi "Note aperte".
2. **Algoritmo per i nuovi certificati generati da rumble**: ECDSA P-256
   (via `rcgen` + `aws-lc-rs`, stesso crypto provider già scelto da
   `librumble` per il TLS). Nessun impatto sulla compatibilità: un server
   Mumble accetta qualunque certificato X.509 valido come credenziale TLS
   client-auth, riconosce l'utente registrato dall'impronta del certificato
   stesso, non dal suo algoritmo. L'identità *importata* dal backup ufficiale
   resta esattamente RSA/SHA-1 as-is — l'algoritmo scelto qui vale solo per
   certificati generati ex novo da rumble.
3. **Storage nativo**: PKCS#12 per identità (stesso formato contenitore
   dell'originale), non PEM — coerente con il fatto che l'import dal backup
   ufficiale richiede comunque un parser PKCS#12, riusato identico per la
   scrittura.

## Cosa è stato implementato

- **`identity` module** (`src/identity/`), nuovo, senza UI (vedi "Note
  aperte" — stesso pattern backend-first di STEP 2 per `net`/`sound`/
  `state`, prima che STEP 4 aggiungesse la prima schermata reale):
  - `Identity` (`mod.rs`): `label` + `cert_der`/`key_der` (entrambi DER).
    `Debug` implementato a mano (non derivato) per non stampare mai
    `key_der` nei log — stessa cautela applicata a `ClientCertificate`.
  - `generate.rs`: `generate_identity(label)` — chiave ECDSA P-256
    (`rcgen::KeyPair::generate()`, che la sceglie di default), CN = label,
    validità = default di `rcgen::CertificateParams` (1975–4096, di fatto
    "per sempre") invece di un fisso "20 anni" come l'originale: Mumble non
    condiziona nulla alla scadenza del certificato, quindi non c'è un motivo
    comportamentale per replicare quella scelta specifica.
  - `pkcs12.rs` (privato): wrapper minimo su `p12_keystore` —
    `write(label, cert_der, key_der)` e `read(data, password)`. Password
    vuota per lo storage nativo (`EMPTY_PASSWORD`), stessa convenzione
    dell'originale (`CertWizard::exportCert`'s `PKCS12_create(SSL_STRING(
    ""), ...)`) — la confidenzialità del file resta affidata ai permessi
    della cartella per-utente, stesso confine di fiducia dell'originale.
    `mumble_compat.rs` importa solo `read`, mai `write`, così la proprietà
    "l'import è di sola lettura" è strutturale, non solo convenzionale.
  - `store.rs`: `IdentityStore` — un file `.p12` per identità sotto la
    cartella app-data per-utente standard (`directories::ProjectDirs::
    from("info.mumble", "rumble", "rumble")`, sottocartella `identities/`).
    Territorio nuovo, non un porting: il client Qt originale ha
    un'identità globale unica incorporata nelle proprie `QSettings`, nessun
    file per-identità. Nome file = timestamp di creazione (nanosecondi), non
    derivato dalla label (mutabile, testo libero) — evita collisioni tra
    identità con la stessa label; la label stessa vive solo dentro il
    contenuto del `.p12`. `generate`/`save`/`list`/`load`/`delete`; `list`
    salta silenziosamente un singolo file corrotto invece di far fallire
    l'intera lista.
  - `mumble_compat.rs`: `find_official_backup()` (cerca
    `MumbleAutomaticCertificateBackup.p12` nella cartella Documents
    dell'utente via `directories::UserDirs::document_dir()`, stessa
    posizione di default dell'originale — `QStandardPaths::
    DocumentsLocation`) e `import_official_backup(store, path, password,
    label)` (`std::fs::read`, mai scrittura sul file originale; salva una
    *copia* in `IdentityStore`).
  - `error.rs`: `IdentityError`, scritto a mano (non `thiserror` — nessuna
    dipendenza del genere esiste altrove nel workspace o in `librumble`,
    stessa convenzione osservata lì).
- **`net::client_cert_tls`** (`src/net/client_cert_tls.rs`), nuovo:
  `mumble_client::tls::client_config()` fissa `.with_no_client_auth()` (il
  suo stesso doc comment lo dichiara deliberato — l'identità è un concetto
  applicativo lì, non TLS). Non potendo modificare `librumble`, questo
  modulo costruisce un proprio `rustls::ClientConfig`, reimplementando in
  modo indipendente lo stesso verificatore "accetta qualunque certificato
  server" che `mumble_client::tls` documenta (rispecchia `libmumble`'s
  `TLS.cpp::verifyCallback`, PORTING.md §8) — non copiando il tipo privato
  `AcceptAnyServerCert` di quel modulo, che non è esportato — più
  `.with_client_auth_cert(cert_chain, key)`. Stessa firma di
  `mumble_client::tls::connect` (`std::io::Result<TlsStream<IO>>`), così
  `run_connection` sceglie fra i due path in modo uniforme.
- **`net::bridge::ConnectParams`**: nuovo campo `identity:
  Option<identity::ClientCertificate>`. `run_connection` sceglie fra
  `client_cert_tls::connect` (se presente) e `tls::connect` (altrimenti,
  comportamento STEP 2 invariato).

## Dipendenze aggiunte (sign-off esplicito richiesto e ottenuto prima di modificare `Cargo.toml`)

```toml
[dependencies]
rustls = "0.23.42"
tokio-rustls = "0.26.4"
rcgen = { version = "0.14.8", default-features = false, features = ["aws_lc_rs"] }
p12-keystore = "0.3.1"
directories = "6.0.0"
```

- `rustls`/`tokio-rustls`: già transitive via la feature `rustls` di
  `mumble-client`, qui promosse a dirette — stesse identiche versioni già
  pinnate da `librumble` (nessuno skew nel grafo delle dipendenze) — perché
  `net::client_cert_tls` costruisce il proprio `ClientConfig` invece di
  usare solo `mumble_client::tls::connect`.
- `rcgen`: generazione certificati self-signed. `default-features = false`
  + `features = ["aws_lc_rs"]` invece del default (`crypto`, `pem`, `ring`)
  per usare lo stesso crypto backend di `librumble` (coerenza nel
  workspace) senza portarsi dietro anche `ring`; `pem` non serve, si lavora
  solo in DER.
- `p12-keystore`: parsing/scrittura PKCS#12 puro Rust, API di alto livello
  modellata su Java KeyStore, manutenuta attivamente (ultimo aggiornamento
  2026-06-19, 7.2M download totali). Preferita a `p12` (crate più vecchio,
  fermo dal 2022) e al più basso livello `pkcs12` di RustCrypto (di cui
  `p12-keystore` stesso è un wrapper) — feature di default (`pbes1`)
  necessaria per leggere PKCS#12 con schemi di cifratura legacy
  (RC2/3DES), quelli che `PKCS12_create` di OpenSSL produceva storicamente
  e che l'originale client Mumble usa via chiamata diretta all'API OpenSSL.
- `directories`: percorsi standard per-OS (`ProjectDirs` per lo storage
  nativo di rumble, `UserDirs::document_dir()` per individuare la cartella
  Documents dov'è il backup ufficiale) — nessuna libreria di questo tipo
  era presente prima in `rumble`.

## Deviazioni dal piano

- Nessuna UI in questo STEP (vedi "Note aperte") — decisione dichiarata
  esplicitamente all'utente prima di iniziare l'implementazione, non
  scoperta a lavoro fatto: `PLAN.md` non impone una UI per STEP 3, e STEP
  2 aveva già stabilito lo stesso pattern "backend prima, UI quando
  l'STEP che la richiede arriva" per `net`/`sound`/`state`.
- L'intero modulo `identity` porta un `#![allow(dead_code,
  unused_imports)]` a livello di modulo (in `mod.rs`, con commento
  esplicativo) invece di uno per funzione come il precedente
  `NetworkBridge::disconnect` di STEP 2 — qui la maggioranza della
  superficie pubblica del modulo (inclusi i `pub use` di re-export, che
  `rumble` essendo un binario e non una libreria segnala come "unused"
  allo stesso modo delle funzioni) è in questa posizione, non un singolo
  metodo isolato.
- I due fixture PKCS#12 di test (`tests/fixtures/mumble_backup_{legacy,
  modern}.p12`) sono stati generati con il CLI `openssl` reale (RSA 2048,
  self-signed, password vuota) invece che con lo scrittore di rumble
  stesso, apposta per testare l'interoperabilità con l'output reale di
  OpenSSL (quello che il client Mumble originale produce) e non solo un
  round-trip del proprio codice — uno schema legacy (RC2/3DES, via
  `openssl pkcs12 -legacy`) e uno moderno (PBES2/AES-256, default di
  OpenSSL 3.x), non sapendo con quale versione di OpenSSL sia stato
  effettivamente compilato il client dell'utente.

## Copertura test

`cargo test` (nel devcontainer): 21 test totali nel binario, tutti
passanti (14 nuovi in questo STEP, 7 preesistenti da STEP 1/2).

- **`identity::generate::tests`** (3 test): certificato/chiave generati sono
  DER validi (verificato facendoli riparsare da `p12_keystore`, lo stesso
  parser che `store.rs` userà), la label è preservata as-is, due identità
  generate hanno chiavi/certificati diversi.
- **`identity::pkcs12::tests`** (2 test): round-trip scrittura→lettura
  preserva `cert_der`/`key_der` byte-per-byte; una password sbagliata in
  lettura viene rifiutata.
- **`identity::store::tests`** (3 test): `generate` compare in `list`;
  `delete` lo rimuove dalla lista; due identità generate in sequenza non
  collidono (nomi file basati su timestamp).
- **`identity::mumble_compat::tests`** (5 test): import riuscito sia dal
  fixture PKCS#12 legacy (RC2/3DES) sia da quello moderno (PBES2/AES-256) —
  prova l'interoperabilità con output OpenSSL reale, non solo con lo
  scrittore proprio di rumble; il file originale non viene modificato
  dall'import (confrontato byte-per-byte prima/dopo); una password sbagliata
  viene rifiutata; `find_official_backup` risponde in modo coerente con
  l'esistenza reale del file nella cartella Documents di questo ambiente
  (non esaustivo — non si può forzare "nessuna cartella Documents" in modo
  portabile — ma copre il caso comune a costo zero).
- **`net::client_cert_tls::tests`** (1 test): un mock server `rustls`
  (verificatore client-cert "accetta qualunque cosa", stesso principio di
  `AcceptAnyServerCert` ma lato server, codice di solo test — i server
  Mumble reali si comportano allo stesso modo, non validano la catena del
  certificato client) riceve esattamente il certificato dell'identità
  generata durante l'handshake — prova che `connect` lo presenta davvero
  come credenziale TLS client-auth, non solo che compila.

**Non testato in automatico, per motivi dichiarati esplicitamente** (nessuna
categoria "I/O reale"/`gpui` di `PLAN.md` qui — tutto ciò che segue è
testabile in linea di principio, ma fuori scope per questo STEP):

- Import da `QSettings`/registro di Windows/plist di macOS: non
  implementato affatto in questo STEP (decisione esplicita, vedi sopra),
  quindi nessun test da scrivere.
- Verifica contro un'installazione Mumble ufficiale reale (non solo
  fixture generati con `openssl` CLI): non eseguita — nessuna
  installazione Mumble reale disponibile in questo ambiente di sviluppo
  (verificato: nessuna cartella `~/.config/Mumble`/`~/.local/share/Mumble`
  su questa macchina). I fixture `openssl` sono la miglior approssimazione
  disponibile (stessa libreria — OpenSSL — usata dal client reale).
- Verifica end-to-end contro un vero server Mumble con un'identità
  registrata (per confermare che il server riconosce davvero l'utente
  dall'impronta del certificato client): non eseguita in questo STEP —
  richiederebbe modificare lo stato "registrato" sul server di test
  reale, vietato dal vincolo standing del progetto ("mai
  modificare stato server-visibile" — vedi `COMPAT_TESTING.md` di
  `librumble`). Il test `net::client_cert_tls` con mock server locale copre
  il meccanismo TLS stesso senza questo rischio.

`cargo clippy --workspace --all-targets -- -D warnings`: pulito.
`cargo build --workspace` (non solo `check`): binario linkato e verificato
vivo con un run reale nel devcontainer (stesso schema STEP 1/2 — `cargo
check` da solo non è prova sufficiente, vedi le note di STEP 1).

## Note aperte per gli STEP successivi

- **Nessuna UI collegata**: `identity` esiste solo come backend. STEP 8
  (server list & dialog di connessione) e/o STEP 9 (impostazioni) dovranno
  aggiungere: un selettore di identità, un modo per invocare `generate`/
  `import_official_backup`/`delete` dall'interfaccia, ed eventualmente
  associare un'identità di default per server. `ConnectParams::identity`
  è già pronto a riceverla.
- **Import da `QSettings`/registro/plist non implementato**: la
  maggioranza degli utenti Mumble con un'identità funzionante non ha mai
  scritto `MumbleAutomaticCertificateBackup.p12` (si scrive solo quando il
  client ha dovuto rigenerare/importare un certificato, o con `--certdir`
  esplicito) — quindi il workflow di compatibilità implementato qui copre
  un sottoinsieme degli utenti reali. Se in futuro si vuole coprire il
  caso comune, serve: su Linux, un parser del formato INI di Qt
  (`~/.config/Mumble/Mumble.conf`, chiave `net/certificate` sotto `[net]`,
  serializzazione `QByteArray` specifica di Qt — non verificata in questo
  STEP, nessuna installazione Mumble reale disponibile per confermarne il
  formato esatto su disco); su Windows, lettura del registro
  (`HKEY_CURRENT_USER\Software\Mumble\Mumble\net\certificate`, richiede
  `winreg`); su macOS, un parser plist
  (`~/Library/Preferences/info.mumble.Mumble.plist`). Tre dipendenze/
  percorsi nuovi, nessuno verificabile in questo ambiente Linux per le
  ultime due piattaforme — scope esplicitamente rimandato dalla
  discussione di design pre-implementazione.
- **Password del backup ufficiale**: `import_official_backup` accetta
  qualunque password passata dal chiamante; nessuna UI la richiede ancora
  (arriva con STEP 8/9). Il default dell'originale è stringa vuota
  (verificato nei fixture di test), ma un utente che ha impostato una
  password non vuota per il proprio backup non è coperto da un default
  automatico — la UI futura dovrà offrire un campo password con fallback
  a stringa vuota, non solo provare `""` silenziosamente.
- `IdentityStore::list` scarta silenziosamente i file `.p12` che non
  riesce a caricare (corrotti, password diversa da quella attesa, ecc.)
  invece di segnalarli — accettabile finché non esiste una UI che deve
  comunque decidere come mostrare un errore per-identità; da rivedere
  quando quella UI arriva.
