# STEP 1 — Scaffolding e prima finestra

Stato: **fatto**.

## Cosa è stato implementato

- Workspace Cargo `rumble/` separato da `librumble/`, con `crates/rumble`
  come unico membro e path-dependency su
  `librumble/crates/mumble-client`.
- Repository Git locale inizializzato (`git init`), primo commit di scaffold
  già presente prima di questo STEP.
- Asset sonori: 34 file `.ogg` copiati dal pacchetto sonoro standard di Mumble in
  `crates/rumble/assets/sounds/` (sostituiscono il set originale di Mumble).
  `PluginMessage.ogg` resta inutilizzato per ora (nessun evento plugin da
  portare, i plugin sono fuori scope).
- Dipendenze GUI aggiunte a `crates/rumble/Cargo.toml`:
  - `gpui = "=0.2.2"`
  - `gpui-component = "=0.5.1"`
  - `gpui-component-assets = "=0.5.1"`
- `src/main.rs`: prima finestra funzionante (vuota), 1024×768, titolo
  "rumble", tramite `Application::new().with_assets(Assets).run(...)` +
  `gpui_component::init(cx)`. Build e avvio verificati per davvero (vedi
  "Correzione" sotto): `cargo build` produce il binario, l'esecuzione resta
  viva sotto sessione Wayland reale finché non viene terminata, `cargo
  test` compila e linka il target di test (0 test presenti, atteso).
- Layout moduli base creato (stub, un doc-comment ciascuno che rimanda allo
  STEP che li riempirà):
  - `src/net/mod.rs` → STEP 2 (bridge Tokio verso `mumble-client`)
  - `src/audio/mod.rs` → STEP 6b (`cpal`, DSP voce)
  - `src/ui/mod.rs` → widget `gpui`/`gpui-component`, isolati qui
  - `src/state/mod.rs` → stato applicativo condiviso rete/UI
  - `src/sound/mod.rs` → STEP 2 (`SoundEngine` via `rodio`)

## Deviazioni dal piano

- **Correzione fattuale**: `PLAN.md` assumeva `gpui`/`gpui-component`
  disponibili solo come dipendenza Git (pre-1.0, "pinnare un rev
  specifico"). Verifica diretta (crates.io API + tarball scaricati) ha
  confermato che **entrambe sono pubblicate su crates.io**
  (`gpui 0.2.2`, `gpui-component 0.5.1`, quest'ultima aggiornata
  2026-02-05). Pinning quindi via versione esatta in `Cargo.toml` invece che
  via rev Git — più semplice e riproducibile. `PLAN.md` è stato aggiornato
  di conseguenza (sezione "Vincoli di progetto" e tabella riassuntiva).
- Confermato via sorgente scaricato che il renderer HTML "simple" citato nel
  piano per il Log corrisponde a `gpui_component::text::html()` (basato su
  `markdown` 1.0 + `html5ever`, nessuna feature `webview`/`wry` abilitata di
  default — coerente col vincolo "niente WebView/JS" del progetto).
- **Correzione**: una prima verifica di questo STEP (basata su `cargo
  check` + un `cargo run` troncato da un timeout di pochi secondi) aveva
  concluso erroneamente che la finestra fosse già stata avviata con
  successo. In realtà `cargo check` non invoca il linker e il `cargo run`
  troncato era ancora in fase di compilazione, non in esecuzione: il
  binario non esisteva nemmeno su disco. Il link falliva per librerie di
  sistema mancanti (`-lxkbcommon`, `-lxkbcommon-x11` — presenti solo le
  `.so.0` runtime, non i pacchetti `-devel` con i symlink richiesti dal
  linker). L'utente ha installato `libxkbcommon-devel` e
  `libxkbcommon-x11-devel` (Fedora 44) fuori da questa sessione; con questi
  presenti, `cargo build`/`cargo run`/`cargo test` linkano e funzionano
  correttamente, verificato con un avvio reale del binario (processo vivo
  oltre i 2s, terminato esplicitamente, non per crash).
- **Devcontainer aggiunto** (`.devcontainer/`, Dockerfile + devcontainer.json
  + README) per evitare di dover replicare l'installazione manuale di
  librerie di sviluppo su ogni macchina host: immagine Debian bookworm con
  Rust 1.93.1 (allineata al toolchain che ha risolto `Cargo.lock`, non al
  `rust-version = "1.85"` — MSRV dichiarata del solo codice di `rumble`) e
  tutte le librerie Linux richieste da `gpui` (stesso elenco documentato da
  zed-industries/zed) + ALSA per `cpal` (STEP 6b). Pensato per **Podman**
  (`--userns=keep-id` per non lasciare file di proprietà di root sull'host).
  Monta l'intera cartella padre `mumble-voip/` (non solo `rumble/`) perché
  la path-dependency verso `librumble` esce dal repository. Verificato
  end-to-end dentro al container: `cargo build`, `cargo test`, e un avvio
  reale della finestra con passthrough di Wayland/PipeWire (`$XDG_RUNTIME_DIR`)
  e GPU (`/dev/dri`) dall'host — vedi `.devcontainer/README.md` per il
  workaround Vulkan software (`lavapipe`) su GPU AMD troppo recenti per il
  Mesa di bookworm.

## Copertura test

Nessun test unitario aggiunto in questo STEP. Motivazione (convenzione
"test unitari" introdotta in `PLAN.md` dopo questo STEP, applicata qui
retroattivamente): lo scaffold non introduce alcuna logica non-UI/
non-hardware da testare — solo struttura di workspace, dipendenze e una
finestra `gpui` vuota (`Render` senza contenuto, nessuno stato applicativo).
I moduli `net`/`audio`/`state`/`sound` sono stub senza corpo. La prima
logica testabile arriverà con STEP 2 (state machine
connesso/disconnesso/errore, mapping evento→file audio nel `SoundEngine`).

## Note aperte per lo STEP successivo (STEP 2 — Bridge di rete)

- Il modulo `net` deve ospitare un runtime Tokio dedicato (thread separato)
  che possiede la `Connection` di `mumble-client`, con canali async verso
  l'executor `gpui` (vedi "Vincoli di progetto" in `PLAN.md`).
- Il modulo `sound` deve introdurre il `SoundEngine` basato su `rodio`, su
  uno stream di output separato da quello vocale, e cablare i primi due
  eventi (`ServerConnected`, `ServerDisconnected`).
- Nessuna feature `gpui-component` è stata ancora esercitata a parte
  `init(cx)`: i widget veri e propri (tree, HTML renderer, ecc.) arriveranno
  dagli STEP 4/5 in poi.
