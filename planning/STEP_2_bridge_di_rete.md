# STEP 2 — Bridge di rete

Stato: **fatto**.

## Cosa è stato implementato

- **`net` module** (`src/net/mod.rs` + `src/net/bridge.rs`): `NetworkBridge` possiede un
  runtime Tokio dedicato (`tokio::runtime::Builder::new_current_thread()`) su un thread
  separato (`std::thread`), come da vincolo "Async runtime" di `PLAN.md`. Comunica con
  l'esterno via due canali `async_channel` (executor-agnostico, letto da un task
  `cx.spawn` di gpui in `main.rs`, non da Tokio):
  - `NetCommand` (in ingresso, non pubblico oltre il modulo): `Connect(ConnectParams)`,
    `Disconnect`.
  - `NetEvent` (in uscita, pubblico): `ServerConnected`,
    `ServerDisconnected { reason: Option<String> }`.
  - `command_loop` processa un comando alla volta, al massimo una connessione attiva
    (`tokio::task::JoinHandle::abort()` su un nuovo `Connect` o su `Disconnect`).
  - `run_connection`: TCP connect (`tokio::net::TcpStream`) → TLS
    (`mumble_client::tls::connect`, `rustls_pki_types::ServerName`) → handshake
    (`mumble_client::connection::Connection::from_stream`) — rispecchia esattamente
    `mumble-client`'s own `live_compat.rs` example.
  - `drive_connection`: generica su `S: AsyncRead + AsyncWrite + Unpin` (non solo TCP+TLS
    reali) — invia `ServerConnected`, poi loop `tokio::select!` fra keepalive `Ping`
    (`ping::PING_INTERVAL`, 5s) e `Connection::next_event()`, fino a `Event::Closed`/errore/
    abort, poi invia `ServerDisconnected`. I messaggi `Event::Message` decodificati vengono
    letti (per non bloccare il loop) ma non ancora inoltrati altrove — STEP 4/5 li
    smisteranno in stato canali/utenti/chat.
  - `NetworkBridge::connect`/`disconnect`: API pubblica minimale; `disconnect` non è ancora
    chiamata da nessuna parte (nessuna UI di connessione — arriva con STEP 8), marcata
    `#[allow(dead_code)]` con commento esplicito.
- **`sound` module** (`src/sound/mod.rs`): `SoundEngine` via `rodio` (`DeviceSinkBuilder::
  open_default_sink()` + `Mixer`), stream di output indipendente dal percorso voce (STEP 6b,
  non ancora esistente). `SoundEvent` enum con i due varianti introdotti da questo STEP
  (`ServerConnected`, `ServerDisconnected`); asset `.ogg` incorporati a compile-time
  (`include_bytes!`) invece che letti da filesystem a runtime, per non dipendere dal layout
  di installazione (pacchettizzazione è STEP 10). `SoundEngine::new()` è fallibile
  (nessun dispositivo audio disponibile) e trattato come non fatale ovunque venga usato.
- **`state` module** (`src/state/mod.rs`): `ConnectionState` (`Disconnected` / `Connected` /
  `Error(String)`, PLAN.md STEP 2: "stato applicativo base connesso/disconnesso/errore"),
  con `apply(&NetEvent)` che fa il fold di un evento di rete nello stato successivo.
- **`main.rs`**: cablaggio finale — spawn di `NetworkBridge`, apertura best-effort di
  `SoundEngine`, apertura finestra (`RumbleWindow` ora porta `ConnectionState`), un task
  `cx.spawn` che legge `net_events` per tutta la vita dell'app, aggiorna `ConnectionState`
  sull'`Entity` della finestra (`cx.notify()`) e riproduce il suono corrispondente. Il
  bridge di rete viene spostato dentro la closure del task (`let _net_bridge = net_bridge;`)
  solo per tenerlo in vita quanto il task stesso — non per usarlo lì.
  - **Aggiunta temporanea per la verifica manuale**: `auto_connect_params_from_env()` legge
    `RUMBLE_AUTO_CONNECT_{HOST,PORT,USERNAME,PASSWORD}` e, se `HOST` è presente, chiama
    `net_bridge.connect(...)` all'avvio — non c'è ancora un dialog di connessione (STEP 8),
    quindi è l'unico modo per esercitare `ConnectParams`/`connect()` con un server reale
    prima di allora, sullo stesso schema già usato da `mumble-client`'s
    `live_compat.rs`. Superata (ma non necessariamente rimossa) da STEP 8.

## Dipendenze aggiunte (sign-off esplicito richiesto e ottenuto prima di modificare `Cargo.toml`)

```toml
[dependencies]
tokio = { version = "1.53", features = ["rt", "net", "time", "macros"] }
async-channel = "2"
rodio = "0.22"
rustls-pki-types = "1.15"

[dev-dependencies]
tokio = { version = "1.53", features = ["io-util"] }
```

- `tokio`: già transitiva via `mumble-client`, qui promossa a diretta. `macros` era stata
  inizialmente messa solo in `[dev-dependencies]` (per `#[tokio::test]`) ma si è rivelata
  necessaria anche nel binario stesso — `tokio::select!` (usato in `drive_connection`)
  richiede la feature `macros` indipendentemente da `#[tokio::main]`/`#[tokio::test]`; non
  era ovvio dalla documentazione consultata prima del sign-off, scoperto da un errore di
  compilazione reale (`could not find select in tokio`). Corretto spostando `macros` in
  `[dependencies]` — stessa feature già approvata, solo nella tabella sbagliata.
- `rustls-pki-types` invece di `rustls` per intero: `mumble_client::tls::connect` richiede
  un `rustls::pki_types::ServerName<'static>`, ma quel modulo è
  `pub use pki_types::*` — cioè letteralmente il crate `rustls-pki-types` — quindi
  dipendere direttamente da quest'ultimo dà lo stesso tipo senza portarsi dietro l'intero
  `rustls` (già presente solo transitivamente via la feature `rustls` di `mumble-client`).

## Deviazioni dal piano

- **Scoperta ambientale**: il vincolo GPU/ALSA del devcontainer, documentato in STEP 1 come
  rilevante da STEP 6b (`cpal`) in poi, si applica già da questo STEP — `rodio` dipende da
  `cpal`→`alsa-sys`, che richiede `libasound2-dev` in fase di build (non solo a runtime).
  Sull'host manca (`pkg-config` non trova `alsa`); build/test/run verificati nel
  devcontainer, che la include già (nessuna modifica al `Dockerfile` necessaria). Nessun
  aggiornamento a `PLAN.md` necessario: la nota "librerie richieste da `gpui`/`cpal` già
  installate" in STEP 1 copriva già questo caso, solo con una tempistica diversa da quella
  originariamente assunta.
- **`main.rs` porta un hook di auto-connect temporaneo via env var** (vedi sopra), non
  esplicitamente richiesto da `PLAN.md` per questo STEP ma necessario per verificare il
  bridge contro un server reale prima che esista un dialog di connessione (STEP 8). Pattern
  mutuato direttamente da `mumble-client`'s `live_compat.rs` (stesso spirito: env-var
  gated, mai hard-coded, nessuna modifica di stato server-visibile).

## Copertura test

`cargo test` (nel devcontainer): 7 test, tutti passanti.

- **`state::tests`** (4 test): `ConnectionState::apply` — stato iniziale, transizioni
  `ServerConnected`→`Connected`, `ServerDisconnected{None}`→`Disconnected`,
  `ServerDisconnected{Some}`→`Error`. Pura state machine, nessuna I/O.
- **`sound::tests`** (1 test): ogni `SoundEvent` decodifica correttamente il proprio asset
  `.ogg` incorporato (`rodio::Decoder::new`) — verifica la mappatura evento→file senza
  toccare un dispositivo audio reale.
- **`net::bridge::tests`** (2 test): `drive_connection` (non `run_connection`, che fa il vero
  TCP+TLS) testata via `tokio::io::duplex`, stesso schema già usato da `mumble-client`'s
  proprio `connection.rs`/`handshake.rs`: un "server" finto completa l'handshake, poi (a)
  chiude pulito → verifica `ServerConnected` poi `ServerDisconnected{reason: None}`; (b)
  scrive un frame con un tipo noto (`Ping`) ma payload protobuf non valido → verifica
  `ServerConnected` poi `ServerDisconnected{reason: Some(_)}`.

**Non testato in automatico, verificato manualmente invece** (categoria "I/O reale" di
`PLAN.md`, esplicitamente esentabile da unit test):
- `run_connection`'s TCP+TLS+handshake reali: verificato con un run manuale nel
  devcontainer contro il server di test reale (credenziali fornite a
  runtime, mai nel repository; username `rumble-test` per non collidere con altri client
  di test) — handshake completato, `ServerConnected` osservato, connessione rimasta viva
  (keepalive `Ping` incluso) per la finestra di osservazione, terminata cleanly (nessuna
  modifica di stato server-visibile, coerente col vincolo standing su questo server).
- `SoundEngine::new()`/`.play()` (dispositivo audio reale via `cpal`/ALSA): verificato che
  l'app si avvia e resta viva anche quando il dispositivo audio non è disponibile (nessun
  `/dev/snd` passato al devcontainer in questa sessione — errori ALSA solo su stderr,
  nessun panic, `sound_engine = None` gestito correttamente).
- Finestra `gpui` reale: riavviata nel devcontainer con fallback software Vulkan
  (`lavapipe`, stesso workaround GPU AMD documentato in STEP 1), processo vivo oltre la
  finestra di osservazione, non crashato.

`cargo clippy --workspace --all-targets -- -D warnings`: pulito (clippy installato
transitoriamente nel devcontainer per questa verifica, non è nel `Dockerfile` — da valutare
se aggiungerlo permanentemente in uno STEP futuro se si vuole automatizzarlo).

## Note aperte per gli STEP successivi

- `Event::Message` decodificati da `drive_connection` sono attualmente scartati (solo letti
  per tenere vivo il loop). STEP 4 (channel tree/user list) e STEP 5 (log/chat) dovranno
  estendere `NetEvent` (o introdurre un canale/tipo separato) per inoltrare `ChannelState`/
  `UserState`/`TextMessage`/etc. verso lo stato applicativo.
  `HandshakeOutcome` (channel/user states iniziali, prima di `ServerSync`) viene scartato in
  `run_connection` (`_outcome`) per lo stesso motivo — STEP 4 dovrà consumarlo per popolare
  lo stato iniziale del channel tree.
- `command_loop`: un nuovo `Connect` mentre una connessione è già attiva abortisce quella
  vecchia senza emettere un `ServerDisconnected` per essa (vedi commento nel codice) — non
  osservabile finché non esiste una UI che permetta di riconnettersi (STEP 8), da rivedere
  se STEP 8 vuole un evento esplicito anche in quel caso.
- L'hook `auto_connect_params_from_env()` in `main.rs` è un ponte temporaneo verso STEP 8
  (server list & dialog di connessione), non pensato per sopravvivere indefinitamente.
- `rustls_pki_types::ServerName::try_from(String)` non valida che l'host sia effettivamente
  risolvibile/raggiungibile, solo che sia un nome DNS sintatticamente valido — errori di
  rete restano quelli di `TcpStream::connect`/`tls::connect`, già gestiti.
