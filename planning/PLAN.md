# rumble — piano di implementazione

`rumble` è un nuovo client Mumble cross-platform (Windows, Linux, possibilmente
Mac), costruito su [`librumble`](../../librumble) (porting Rust di
`libmumble`). Sostituisce l'approccio "logica hardwired nella UI" del client
Qt originale (`mumble/`) con un'architettura a strati: protocollo in
`librumble`, business logic applicativa e GUI in `rumble`.

Questo documento nasce da una sessione `/grill-me` (2026-07-25) e registra le
decisioni prese. Va aggiornato solo se una decisione viene rivista in una
sessione di grilling successiva — non silenziosamente durante
l'implementazione.

## Vincoli di progetto

- **Niente plugin**: la meccanica di plugin di Mumble (lettura memoria di
  gioco per audio posizionale, overlay hooking) non viene portata. È troppo
  complessa e specifica per piattaforma per un client Rust "alte
  performance". L'audio posizionale torna in scope solo come STEP futuro (15),
  con un meccanismo diverso da rivalutare in una sessione di grilling dedicata.
- **Niente overlay in-game**: resta permanentemente fuori scope (richiede
  hook OS-specifici pesanti, DLL injection su Windows, compositor hooking su
  Linux). Sostituito dalla **Talking UI** (STEP 7, v1): una finestra normale
  always-on-top che mostra solo il canale corrente e lo stato "chi parla" —
  nessun hook OS richiesto.
- **GUI**: [`gpui`](https://github.com/zed-industries/zed/tree/main/crates/gpui)
  + [`gpui-component`](https://github.com/longbridge/gpui-component) come
  libreria di widget (tree, tabs, dock layout, e il renderer "simple HTML"
  usato per il Log, esposto come `gpui_component::text::html()`). **Nota
  (verificato in STEP 1)**: entrambe sono pubblicate su crates.io (`gpui
  0.2.2`, `gpui-component 0.5.1`) — non serve una dipendenza git; versioni
  pinnate esatte (`=`) in `Cargo.toml` vista la fase pre-1.0. Isolare l'uso
  di `gpui-component` dietro un modulo interno `ui::` per contenere il blast
  radius di un'eventuale sostituzione futura.
- **Audio**: [`cpal`](https://github.com/RustAudio/cpal) per cattura/playback
  a bassa latenza sul percorso voce, con mixer e AEC/NS/AGC custom via
  bindings a `webrtc-audio-processing`. I suoni di notifica (eventi, non
  voce) sono su un percorso separato via `rodio` (vedi sotto).
- **Async runtime**: `librumble`/`mumble-client::Connection<S>` è vincolato a
  `tokio::io::{AsyncRead, AsyncWrite}` — non è agnostico rispetto al runtime.
  `gpui` ha un proprio executor, incompatibile con l'I/O di Tokio (che
  richiede un runtime Tokio attivo per essere pollato). Soluzione: runtime
  Tokio dedicato su thread separati, esclusivamente per rete/voce, collegato
  alla UI via canali async (`futures`/`async-channel`) letti da un task
  `cx.spawn` di gpui che aggiorna gli `Entity` di stato applicativo.
- **Workspace**: `rumble/` è un workspace Cargo **separato** da
  `librumble/` (non un suo membro), con `mumble-client` come path-dependency.
  Mantiene `librumble` riusabile come libreria pulita senza appesantirla con
  le dipendenze GUI/audio dell'applicazione.
- **Repository**: `rumble/` è un repository Git locale indipendente
  (`git init` eseguito in STEP 1). **Ogni STEP deve produrre almeno un
  commit.**
- **No modifiche a `mumble/`/`libmumble/`**: restano riferimenti di sola
  lettura per colmare i gap di `libmumble`/verificare comportamenti da
  replicare — mai modificati (regola ereditata dal porting `librumble`).
- **Ambiente di build**: `.devcontainer/` (aggiunto in STEP 1, uso Podman)
  fornisce un ambiente riproducibile con tutte le librerie di sistema
  richieste da `gpui`/`cpal` già installate, così da non dover installare
  pacchetti `-devel` sul sistema host per ogni STEP. Vedi
  `.devcontainer/README.md` per l'uso da riga di comando
  (`devcontainer up/exec --docker-path podman`). Non obbligatorio — build
  diretta sull'host resta supportata se le librerie di sistema sono già
  presenti — ma è il modo consigliato per verificare build/test in modo
  riproducibile prima di ogni commit di STEP.

## Convenzioni

- Ogni STEP che comporta scelte di design **non già coperte da questo
  documento** richiede una sessione `/grill-me` dedicata prima
  dell'implementazione. STEP puramente meccanici/già completamente
  specificati qui possono partire senza ulteriore grilling.
- Al completamento di uno STEP, generare
  `rumble/planning/STEP_N_<titolo-significativo>.md` (stesso pattern di
  `librumble/porting/STEP_N.md`): cosa è stato fatto, deviazioni dal piano,
  note aperte per lo STEP successivo.
- Almeno un commit Git per STEP.
- **Test unitari, copertura almeno parziale per STEP**: ogni STEP deve
  accompagnare con test (`cargo test`) la logica non-UI/non-hardware che
  introduce. Ambiti tipicamente testabili: parsing/serializzazione,
  sanitizzatore HTML, motore Markdown, framing/cripto voce (`VoiceSession`),
  state machine di sincronizzazione canali/utenti, persistenza config/server
  list. Ambiti tipicamente non testabili in isolamento — va bene lasciarli
  scoperti da unit test: rendering `Render`/widget `gpui-component`, I/O
  reale `cpal`, interazione con display/finestre; se serve comunque testare
  stato/`Entity` gpui, usare `gpui::TestAppContext` (feature
  `test-support`) invece di aprire una finestra reale. Il riepilogo
  `STEP_N_<titolo>.md` deve dichiarare onestamente la copertura raggiunta:
  cosa è testato, cosa no e perché — "nessuna logica non-UI introdotta in
  questo STEP" è una motivazione valida quanto un elenco di test scritti.
- **Build di debug + script di lancio a fine STEP** (richiesto esplicitamente dall'utente da STEP 5.3
  in poi): dopo build/test/clippy puliti, lasciare `target/debug/rumble` aggiornato e una copia di
  `scripts/run-with-certificate.sh` accanto ad esso (`target/debug/run-with-certificate.sh`) — quello
  script è la fonte tracciata in git, `target/` no, quindi va ricopiata ad ogni STEP.
- **Lingua: solo inglese** (decisione presa esplicitamente dall'utente in una sessione `/grill-me`,
  2026-07-27): tutte le stringhe visibili in UI e tutti i commenti nel codice vanno scritti in
  inglese, senza eccezioni, a partire da questo momento — vale anche per stringhe/commenti già
  esistenti scritti in italiano nei STEP precedenti, da convertire quando toccati. La
  localizzazione/i18n (più lingue selezionabili a runtime) resta esplicitamente fuori scope, rimandata
  a un futuro STEP non ancora numerato. I file `planning/*.md` restano in italiano — non sono
  interessati da questa decisione.
- **Feature mancanti per la parità, scoperte durante uno STEP** (decisione presa in una sessione
  `/grill-me` per STEP 9, 2026-07-30): l'obiettivo dichiarato del progetto è la parità di feature con
  il client Qt originale, tranne per ciò che questo documento esclude esplicitamente (plugin/overlay,
  scorciatoie globali in v1, ecc.). Se durante l'implementazione di uno STEP emerge che l'originale ha
  una feature legata all'ambito dello STEP ma non ancora pianificata da nessuna parte in questo
  documento, non va né implementata di nascosto né semplicemente ignorata: va discussa con l'utente
  seduta stante. Se si decide di posticiparla, va registrata in `rumble/planning/MISSING_FEATURES.md`
  (motivo del rinvio incluso) invece di andare persa — quel file è il punto di recupero per pianificarle
  in un futuro STEP.

## Linee guida UI/UX

Decisioni durature su come usare `gpui`/`gpui-component`, emerse investigando il sorgente vendorizzato
della libreria durante STEP 5.1 (non assunte da documentazione esterna) e valide per ogni STEP
successivo che tocca la UI — non solo per quello specifico step. Il dettaglio narrativo di *come* si è
arrivati a queste regole resta in `STEP_5.1_ui_polish_e_tema.md`; qui restano solo le regole da
applicare.

- **Colori**: mai `rgb(0x...)`/hex letterali per il chrome dell'app (sfondi, bordi, testo di
  UI propria). Sempre i token del tema attivo via il trait `ActiveTheme` (`cx.theme().background`,
  `.foreground`, `.border`, `.muted`, `.accent`, `.sidebar`, ecc. — l'elenco completo è
  `gpui_component::ThemeColor`). Le funzioni di rendering libere (fuori da `Render::render`, senza
  accesso diretto a `cx`/`App`) ricevono i colori necessari come parametro (v. `ui::chat::MessageColors`
  per il pattern) invece di hardcodarli. **Eccezione**: colori che arrivano dal *contenuto* di un
  messaggio/dato (es. `<span style="color">` nella chat) restano quelli — non è chrome dell'app.
- **Inizializzazione**: `gpui_component::init(cx)` va chiamato prima di aprire qualunque finestra, e la
  vista di primo livello di ogni finestra dev'essere avvolta in `gpui_component::Root::new(view, window,
  cx)` — molti widget (`Input`, dialog/sheet/notification interni) assumono che la radice della finestra
  sia un `Root` e vanno in panico altrimenti (visto per la prima volta con `Input` in STEP 5).
- **Tema light/dark**: `gpui_component::init` risolve la modalità di sistema una sola volta, all'avvio.
  Per seguirla anche quando l'utente cambia modalità mentre l'app è aperta, ogni finestra di primo
  livello deve sottoscrivere `window.observe_window_appearance(|window, cx|
  Theme::sync_system_appearance(Some(window), cx))` e tenere viva la `Subscription` (campo
  `_subscriptions: Vec<Subscription>` sulla view, pattern già in `RumbleWindow`/`ChatView`).
- **Temi extra**: `ThemeRegistry::watch_dir(path, cx, on_load)` è l'unica API per caricare temi oltre
  ai due di default — richiede una directory reale su disco (non c'è modo di registrare temi già
  parsati in memoria). I 22 temi built-in del repo `gpui-component` (non inclusi nel pacchetto
  crates.io) sono già vendorizzati in `crates/rumble/assets/themes/` e caricati in `main.rs`. Un
  eventuale selettore tema in UI (STEP 9) legge `ThemeRegistry::global(cx).sorted_themes()` e applica la
  scelta con `Theme::global_mut(cx).apply_config(&theme)`/`Theme::change(...)` — non serve reinventare
  il caricamento.
- **Finestra decorata e ridimensionabile**: `gpui_component::Root::render` avvolge *sempre* il
  contenuto in `window_border()`, che disegna bordo/ombra/hitbox di resize **solo quando
  `window.window_decorations()` è `Decorations::Client`** — con `Decorations::Server` (il default se
  `WindowOptions.window_decorations` resta `None`) non succede nulla, e su ambienti senza decorazioni
  server-side (osservato nell'ambiente di sviluppo di questo progetto) la finestra appare
  completamente piatta, senza chrome né modo di ridimensionarla. Ogni finestra di primo livello che
  vuole controlli standard (min/max/chiudi, drag, resize dai bordi) deve impostare
  `WindowOptions { titlebar: Some(TitleBar::title_bar_options()), window_decorations:
  Some(WindowDecorations::Client), .. }` e aggiungere `gpui_component::TitleBar::new()` come primo
  figlio della view — non serve altro, `window_border()` si attiva da solo.
- **Pannelli ridimensionabili**: per un confine trascinabile tra due sezioni (es. roster/log), usare
  `gpui_component::resizable::{h_resizable, resizable_panel}` invece di `div()` a larghezza fissa —
  gestisce da sé stato/drag-handle/vincoli di dimensione (`.size()`/`.size_range()` per pannello).
- **Icone**: preferire sempre `gpui_component::IconName` (set imbarcato nella libreria, es.
  `Folder`/`CircleUser`/finestra) quando copre il caso d'uso. Solo quando manca un'icona adatta (es.
  microfono/volume, assenti dal set — verificato scorrendo l'intero enum), vendorizzare SVG in stile
  Lucide coerente con quelli già imbarcati (stesso header `stroke="currentColor" stroke-width="2"`) in
  `crates/rumble/assets/icons/rumble/`, serviti da `ui::assets::Assets` (un `gpui::AssetSource` che
  prova prima questi path custom, poi delega a `gpui_component_assets::Assets`) — non duplicare/forkare
  il set esistente, solo integrarlo.
- **Sezioni distinguibili**: ogni pannello/area logica della UI (sidebar, toolbar, area messaggi) deve
  avere un confine visivo esplicito — `bg()`/`border_*_1().border_color()` coi token dedicati del tema
  (`sidebar`/`sidebar_border`, `title_bar`/`title_bar_border`, ecc.), non lasciare due sezioni sullo
  stesso sfondo piatto senza separazione.
- **`v_flex`/colonne stirano i figli in larghezza di default**: `gpui::Style::default()` ha
  `align_items: None`, che si comporta come `stretch` in CSS — un elemento senza larghezza esplicita,
  figlio diretto di un `v_flex` (colonna, asse incrociato = orizzontale), viene forzato alla larghezza
  del contenitore (fino a un eventuale `max_w`) invece di adattarsi al proprio contenuto. Per un elemento
  che deve restringersi al contenuto (es. una bolla di chat) e poi essere allineato a sinistra/destra,
  avvolgerlo in un `h_flex` (riga — lo stretch di default riguarda solo l'asse incrociato, verticale in
  quel caso) con `justify_start()`/`justify_end()`, non lasciarlo come figlio diretto della colonna.
- **URI `data:` in arrivo da altri client Mumble non sono base64 "piatto"**: `Log::imageToImg`
  dell'originale (`mumble/src/mumble/Log.cpp`) percent-codifica il payload e lo spezza ogni 72 caratteri
  con `\n` letterali prima di incorporarlo. Un decoder che fa solo `.trim()` + base64-decode fallisce su
  *qualunque* immagine reale (non solo un formato specifico) — sempre percent-decodificare (via
  `percent-encoding`) e rimuovere gli spazi/newline embedded *prima* del base64-decode; entrambe le
  operazioni sono no-op su un URI già piatto, quindi gestiscono senza distinzione sia lo stile
  dell'originale sia un eventuale base64 semplice.
- **Widget dedicati sopra le primitive fatte a mano**: quando `gpui-component` offre un widget per un
  caso d'uso specifico (es. `avatar::Avatar` per un'immagine utente con fallback a icona/iniziali),
  preferirlo a comporre `img()`/`Icon` a mano — meno codice, comportamento di fallback già corretto.

## STEP — v1 (feature parity core)

### STEP 1 — Scaffolding — ✅ fatto (vedi `STEP_1_scaffolding_e_prima_finestra.md`)
Workspace `rumble/` (`Cargo.toml` workspace, `crates/rumble/`, `git init`),
dipendenze `gpui = "=0.2.2"` / `gpui-component = "=0.5.1"` /
`gpui-component-assets = "=0.5.1"` pinnate su crates.io, prima finestra
funzionante (vuota, `Application::new().with_assets(Assets).run(...)`),
layout moduli base (`net`, `audio`, `ui`, `state`, `sound`, per ora stub).
Asset `.ogg` copiati in `crates/rumble/assets/sounds/` (34 file, dal
pacchetto sonoro standard di Mumble; `PluginMessage.ogg` resta momentaneamente
inutilizzato, nessun evento plugin da portare).

### STEP 2 — Bridge di rete
Runtime Tokio dedicato che ospita `Connection` (rete + eventualmente voce),
canali async verso l'executor di gpui, stato applicativo base
(connesso/disconnesso/errore). Introduce il `SoundEngine` (`rodio`, stream
di output separato da quello vocale) e cabla i primi eventi:
`ServerConnected`/`ServerDisconnected`.

### STEP 3 — Identità e certificati
Generazione/storage/import di certificati self-signed, gestione identità
multiple.

### STEP 4 — Channel tree & user list
UI di navigazione canali/utenti da sync server, selezione, spostamento tra
canali. Cablare suoni: `ChannelJoin(Connect)`, `ChannelLeave(Disconnect)`,
`SelfChannelJoin(Other)`, `UserJoin`, `UserLeave`, `UserRenamed`,
`SelfMute/Unmute/Deaf/Undeaf`, `OtherMutedOther`, `OtherSelfMute`,
`ChannelListeningAdd/Remove`, `UserKicked`, `YouKicked`, `YouMuted`,
`YouMutedOther`, `PermissionDenied`, `Warning`, `Information`,
`CriticalError`, `DebugInfo` (man mano che il relativo evento diventa
disponibile).

### STEP 5 — Log / chat testuale
- **Sanitizzazione HTML in ricezione**: stesso sottoinsieme del client
  originale — bold/italic/color, link con allowlist di schemi (`mumble,
  http, https, gemini, ftp, clientid, channelid, spotify, steam, irc, gg,
  mailto, xmpp, skype`), immagini solo come `data:` URI entro limiti di
  dimensione. Sanitizzatore esplicito e testato in Rust, indipendente dal
  renderer (`gpui-component` riceve solo markup già validato).
- **Input**: due modalità come l'originale, **non content-sniffing** —
  Invio → motore Markdown custom (bold/italic/strikethrough/link/code/
  header/blockquote, porting del comportamento di `Markdown.cpp`); Ctrl+Invio
  → plain text HTML-escapato letterale. **Deviazione intenzionale
  dall'originale**: qualunque sequenza di uno o più newline diventa un
  singolo `<br/>` (l'originale richiede una riga vuota, cioè due invii, per
  ottenere un a-capo — comportamento contro-intuitivo, non riprodotto),
  preservando i newline letterali nei code block.
- **Immagini nel log**: mai overflow — larghezza massima pari al box di
  chat, wrap del testo se non entra su una riga. Click su un'immagine apre
  un viewer in finestra separata, con cornici, a dimensione intera schermo,
  con zoom e pan (deviazione/fix rispetto al client originale, che lascia
  overflow con scrolling e reflow dei messaggi).
- Invio/ricezione messaggi, scrollback. Cablare suoni `TextMessage`,
  `PrivateTextMessage`.

### STEP 5.1 — Sistemazione grafica/UX — ✅ fatto (vedi `STEP_5.1_ui_polish_e_tema.md`)
Step intermedio non pianificato in origine, aperto su richiesta dell'utente prima di STEP 6 per
sistemare l'usabilità dell'interfaccia prodotta da STEP 1-5 (nessuna modifica strutturale al layout).
Le regole durature che ne sono uscite sono in "Linee guida UI/UX" più sopra, da applicare a ogni STEP
successivo che tocca la UI — non serve tornare a questo riepilogo per saperle, solo per il dettaglio
narrativo di come/perché sono state scoperte. Note aperte lasciate a STEP successivi: selettore tema in
UI (STEP 9), decorazioni/resize della finestra `image_viewer`, espandi/collassa canali nel tree ancora
non cablato.

### STEP 5.2 — Sistemazione grafica/UX, round 2 — ✅ fatto (vedi `STEP_5.2_ui_polish_round_2.md`)
Secondo step intermedio, aperto dopo verifica visiva reale di STEP 5.1: fix di un bug reale nel decode
delle immagini `data:` (percent-encoding/line-wrap dell'originale non gestiti — non specifico a `webp`,
qualunque immagine reale ne era colpita), allineamento bolle proprie/altrui a destra/sinistra invece di
sprecare il container, timestamp fissato al bordo della bolla, pulsante scroll-to-bottom + auto-scroll
all'invio, colore username deterministico (deviazione intenzionale, nessun algoritmo del genere esiste
nel client originale — verificato), dialog di conferma sui link esterni (disattivabile in sessione),
stato mute/deaf a icona invece di testo nel roster, avatar utente (`UserState.texture`) via il widget
`avatar::Avatar`. **Nota aperta ad alta priorità**: le icone di finestra/roster restavano invisibili
nello screenshot che ha aperto questo step; l'indagine (asset loading, pipeline SVG→alpha, feature
`debug-embed` di `rust-embed`, contaminazione di `target/` da un build precedente su host) non ha
isolato una causa definitiva verificabile in questo ambiente (nessun accesso a screenshot/pixel reali) —
richiede conferma visiva dell'utente dopo il rebuild pulito già eseguito in questo step.

### STEP 5.3 — Shift+Invio, auto-grow compose box, script di lancio — ✅ fatto (vedi `STEP_5.3_shift_enter_e_script_lancio.md`)
Terzo giro rapido: Shift+Invio inserisce un a capo invece di inviare (nuova azione `InsertNewline` con
binding `"shift-enter"` nel contesto `"Input"` — prima non esisteva alcun binding per quella
combinazione, che finiva per comportarsi come Invio semplice); box di composizione in modalità
`auto_grow(1, 5)` (cresce fino a 5 righe poi scrolla) al posto del vecchio `multi_line(true)` a 2 righe
fisse; script `scripts/run-with-certificate.sh` per lanciare l'app con un'identità a certificato
persistente (via `IdentityStore`) invece che anonima. **Bug reale trovato e corretto verificando dal
vivo**: il tentativo iniziale di riusare l'identità per label falliva sempre (silenziosamente generando
una nuova identità ad ogni run) perché `IdentityStore::load` ricostruisce il label dal nome del file, non
dall'alias PKCS#12 — vedi la nota aperta qui sotto.

**Convenzione di processo aggiunta su richiesta esplicita dell'utente**: al termine di ogni STEP,
lasciare la build di debug (`target/debug/rumble`) più una copia dello script di lancio
(`target/debug/run-with-certificate.sh`, copiato da `scripts/`) nella cartella di build.

### STEP 5.4 — Diagnosi connessione: password, log di debug, motivo di disconnessione visibile — ✅ fatto (vedi `STEP_5.4_diagnosi_connessione.md`)
Aperto da due domande dirette ("è supportata `RUMBLE_AUTO_CONNECT_PASSWORD`?" — sì, già cablata fino ad
`Authenticate.password`; "esiste un log di debug? la password non sembra funzionare" — no, nessun
`tracing` subscriber esisteva). **Bug reale trovato, in due punti composti**: `HandshakeError::Rejected`
porta già `RejectType`/`reason` dal server, ma (1) la `Display` usava `{reject:?}` (Debug grezzo di
Rust, non un messaggio utente) e (2) anche quella stringa veniva scartata del tutto da `main.rs`
(`NetEvent::ServerDisconnected { .. }`) — un tentativo di connessione fallito era invisibile, solo un
suono di disconnessione indistinguibile da qualunque altro motivo. Confermato dal vivo (non ipotizzato):
con `RUST_LOG=rumble=debug`, un tentativo anonimo reale contro il server di test reale restituisce
`Reject { r#type: Some(WrongServerPw), ... }` — quel server ora richiede una password server.

Fix: `net::bridge::describe_handshake_error` (porta lo switch di `MainWindow::msgReject`,
`Messages.cpp`) sostituisce il Debug grezzo con testo curato; `main.rs` ora passa `reason` in chat
(`push_system_message`, stesso trattamento di `PermissionDenied`); `tracing_subscriber` inizializzato
come prima riga di `main()`, filtro da `RUST_LOG` (default `warn`), con alcune righe `tracing::debug!`/
`warn!` nel ciclo di vita della connessione in `net::bridge.rs`. `scripts/run-with-certificate.sh`
guadagna `RUMBLE_PASSWORD`.

### STEP 5.5 — Terzo giro di feedback UI/UX (8 segnalazioni) — ✅ fatto (vedi `STEP_5.5_feedback_ui_ux_round_3.md`)
Lista di 8 segnalazioni su screenshot reali, precedute da tre indagini dedicate su `gpui`/
`gpui-component` (sorgente vendorizzato, letto direttamente) per confermare le cause invece di procedere
per tentativi. Padding roster + icona canale (cartella → gruppo, `IconName` non ha un'icona adatta).
**Bug reale confermato**: un'immagine avvolta in un `<a href>` (bot che linka la propria miniatura)
veniva scartata dal sanitizzatore (`collect_text_runs` non gestiva `<img>` annidato in un link) —
Qt invece la mantiene cliccabile; ora `Inline::Image` porta un `link: Option<String>` opzionale.
**Bug reale confermato**: il bottone "scroll to bottom" richiedeva due click perché il flag one-shot di
`gpui` si consumava contro l'altezza del frame corrente, che poteva essere più corta del reale se
un'immagine era ancora in decodifica — ora scrive un overscroll che il clamping di `gpui` corregge sempre
al frame giusto. **Causa isolata** (non solo ipotizzata) per il doppio click sui canali inaffidabile: il
timer di doppio click di `gpui` su Linux usa tempo reale al momento dell'elaborazione, non il timestamp
della piattaforma, ed è sensibile a frame lenti sotto rendering software — `RosterView` ora tiene un
proprio timer indipendente. Selezione/copia testo reale via trascinamento (scelta esplicita dell'utente
rispetto a un pulsante "copia" più semplice), nuovo elemento `gpui` personalizzato con geometria portata
da `gpui-component::text::inline` (non riusabile direttamente — scope privato, nessun supporto per
`<span style="color">`). Click su nome/canale nell'intestazione di un messaggio seleziona nel tree.
Eventi server (join/leave/move/kick/ban/rename/mute/deafen/priority-speaker/…) ora mostrati come
messaggi di sistema in chat, estendendo la classificazione suoni già esistente in `state::roster` con il
testo corrispondente di `Messages.cpp`. 164 test totali (da 140), nessun nuovo warning clippy.

### STEP 5.6 — Quarto giro di feedback UI/UX (3 segnalazioni, via `/grill-me`) — ✅ fatto (2/3, vedi `STEP_5.6_feedback_ui_ux_round_4.md`)
Prima sessione `/grill-me` esplicita del progetto: ogni punto ambiguo chiarito con l'utente prima di
scrivere codice. **Immagini/emoji ancora invisibili**: verifica diretta (test temporaneo) conferma che
il messaggio HTML reale fornito dall'utente decodifica perfettamente nel sanitizzatore (WebP 64×64, 966
byte, confermato anche fuori da `rumble` con Pillow) — non è un bug del parser. Le icone SVG del roster
sono invece confermate visibili dall'utente, isolando il problema alla pipeline di composizione
*bitmap* di `gpui` (percorso diverso da quello SVG), non risolvibile leggendo solo il codice senza un
display. Aggiunta diagnostica (`tracing::debug!` in `render_image`) e lasciata come nota aperta in
attesa di un run dal vivo con `RUST_LOG=rumble=debug`. **Auto-scroll all'arrivo**: confermato con
l'utente il comportamento standard chat (resta agganciato al fondo solo se già lì, mai se si sta
leggendo cronologia) — `ChatView` guadagna `push_incoming`/`push_system_message` che avvolgono
`ChatLog`'s con questo check, usati uniformemente per messaggi utente e di sistema. **Messaggi server
subtle**: confermato lo scope (tutti i messaggi di sistema, non solo eventi roster) — nuova
`render_system_message`, riga inline "HH:MM Server: testo" senza bolla. 164 test (nessuna nuova logica
non-UI testabile in questo giro), nessun nuovo warning clippy.

**Pulizia post-hoc (`/simplify`, dopo STEP 5.6b, prima di iniziare STEP 6)**: due round, il secondo su
richiesta esplicita dell'utente per coprire tutto il codice fino a questo punto (non solo l'ultimo
diff) — deduplicata la tabella `ImageMime`/`gpui::ImageFormat` (4 copie), la risoluzione nome-da-roster,
la mappa tag→stile del sanitizzatore, `push_incoming`/`push_system_message`, i comparatori di
ordinamento del roster (ora `sort_by_cached_key`); `User::texture` passato a `Arc<[u8]>` e il badge
canale di `ChatView::render` non clona più l'intero `Roster`; `ChatMessage` guadagna un campo esplicito
`is_system` al posto del proxy `sender_name.is_none()`. Vedi il riepilogo di questo STEP per il
dettaglio completo e per cosa è stato segnalato ma lasciato invariato.

### STEP 5.7 — Esporre `ServerConfig` lato `rumble` (`allow_html`, ecc.) — ✅ fatto (scope minimo, vedi `STEP_5.6b_immagine_ed_emoji_root_cause.md`)
Emerso mentre si diagnosticava il punto "immagini/emoji invisibili" di STEP 5.6: il client originale
invia un'immagine incollata in chat solo se il server lo consente (`Global::bAllowHTML`, impostato dal
messaggio `ServerConfig` — `mumble/src/mumble/CustomElements.cpp`'s `sendImagesFromMimeData`); se il
server lo vieta, il *mittente* rifiuta silenziosamente in locale ("This server does not allow sending
images.") e non invia nulla — invisibile per qualunque destinatario, `rumble` incluso. `librumble` non
decodifica affatto `ServerConfig` oggi (deliberato: `mumble-client/src/message.rs`'s `Message` enum
decodifica solo ciò che serve finora, il resto in `Message::Other` — vedi il commento di modulo), quindi
`rumble` non ha modo di sapere se un server lo permette o meno.

Lato `librumble` (assegnato all'utente, in parallelo): aggiungere `Message::ServerConfig` in
`message.rs` (branch di decodifica accanto a `TextMessage`/`PermissionDenied`, proto già generato da
`librumble/proto/MumbleTCP.proto:595`).

**Questo STEP (lato `rumble`, una volta atterrato quanto sopra)**:
- `net::bridge.rs`: `drive_connection` inoltra `Message::ServerConfig` come nuovo `NetEvent` (o simile).
- Almeno `allow_html` raggiunge lo stato applicativo — sufficiente per la diagnosi in corso (conferma o
  esclude l'ipotesi `bAllowHTML` per le immagini mai visibili) e per una futura decisione UX (es.
  disabilitare o avvisare nel compose box quando il server non permette HTML/immagini, mirror del
  comportamento del client originale).
- Non necessariamente serve modellare tutti i campi (`message_length`, `max_users`, ecc.) in questo
  STEP — solo quanto basta per la diagnosi; gli altri campi restano una nota aperta per quando servirà
  davvero applicarli (es. troncare i messaggi in uscita a `message_length`).

`librumble` ha decodificato l'intero catalogo di messaggi (non solo `ServerConfig` — vedi
`STEP_5.6b_immagine_ed_emoji_root_cause.md`). Fatto lato `rumble`: `net::bridge.rs` inoltra
`Message::ServerConfig` come `NetEvent::ServerConfig`, con `tracing::debug!` su `allow_html` al punto
di ricezione; tutti gli altri nuovi tipi di messaggio (`UdpTunnel`, `BanList`, `Acl`, `QueryUsers`,
`ContextAction(Modify)`, `UserList`, `VoiceTarget`, `PermissionQuery`, `CodecVersion`, `UserStats`,
`RequestBlob`, `SuggestConfig`, `PluginDataTransmission`) restano ignorati per ora, nessun consumatore.
L'ipotesi `bAllowHTML` per le immagini invisibili è stata comunque esclusa direttamente (il messaggio
con l'immagine risulta arrivato per intero — vedi sotto, la causa reale era nel parsing, non nell'invio).

### STEP 5.6b — Immagini/emoji invisibili: causa reale trovata — ✅ fatto (vedi `STEP_5.6b_immagine_ed_emoji_root_cause.md`)
Seguito diretto di STEP 5.6, sbloccato da un `debug.log` reale fornito dall'utente (catturato con la
riga `incoming text message` aggiunta in STEP 5.6). **Immagine**: causa reale confermata — il bot
manda `<img src=data:...>` senza virgolette; `html5ever` (conforme allo standard, a differenza del
molto più permissivo Qt) assorbe lo slash di self-closing (`/>`) dentro il valore dell'attributo non
quotato, aggiungendo un carattere spurio al payload base64 e rompendone l'allineamento — la decodifica
falliva silenziosamente. Fix in `decode_data_image`: ritenta con `/` finali rimossi solo come
fallback (mai incondizionatamente — un payload valido può legittimamente terminare in `/`), con 2 test
di regressione. **Emoji**: causa reale isolata ma **non risolvibile in `rumble`** — un workaround
esplicito e commentato in `gpui` stesso (`platform/linux/text_system.rs:424-427`, `// HACK: Prevent
crash caused by variation selectors`) scarta silenziosamente qualunque glifo che risolva all'id 3 in
un font riconosciuto come "NotoColorEmoji", collateral damage su glifi emoji reali su questo sistema —
limite upstream di `gpui` (pinnato a `=0.2.2`), non un bug di `rumble`. 166 test totali (da 164),
nessun nuovo warning clippy.

### STEP 5.8 — Image viewer: chrome, singleton, salva/copia — ✅ fatto (vedi `STEP_5.8_image_viewer_chrome_singleton_e_clipboard.md`)
Sessione `/grill-me` su tre bug reali del viewer di STEP 5 (non era davvero a pieno schermo, nessuna
decorazione/chiusura/minimizzazione, dialog multipli su click ripetuti), allargata con un riferimento
visivo (Telegram) a un rifacimento completo. **Fullscreen reale** (`WindowBounds::Fullscreen`, via
`Window::toggle_fullscreen`) — un primo tentativo con `Windowed` senza bordi dimensionata sul display
è stato corretto dopo verifica dal vivo: Wayland non permette a un client di posizionare la propria
finestra in coordinate assolute (limite di `xdg_shell`, non di `gpui`), quindi la finestra non copriva
mai davvero lo schermo; il presupposto "il fullscreen reale rompe la minimizzazione" che aveva motivato
quella scelta si è rivelato infondato una volta letto il codice (`minimize`/`toggle_fullscreen` sono
richieste `xdg_toplevel` indipendenti). Decorazioni disattivate, sfondo
`WindowBackgroundAppearance::Transparent` (backdrop nero all'80%), pulsanti chiudi/schermo intero/
minimizza disegnati da noi che chiamano `Window::minimize_window`/`toggle_fullscreen`/`remove_window`
direttamente (verificato richiamabile dall'interno della finestra). Singolo viewer riciclabile via
`Global<ImageViewerState>` (`WindowHandle` è `Copy`, non un riferimento — nessuna violazione dei
principi Rust, `.update()` fallisce in modo pulito su una finestra già chiusa). Nuovo menu contestuale
(`gpui_component::menu::ContextMenuExt`, mai usato prima) su immagine in chat e nel viewer, fattorizzato
in un unico modulo `ui::image_actions`: "Salva immagine" via il portale nativo XDG (`prompt_for_new_path`,
cartella Immagini di default, nome `image.<ext>`), "Copia immagine" via la nuova dipendenza `arboard`
(il clipboard di `gpui` non scrive mai un mime immagine reale su Linux — verificato sia alla `0.2.2`
pubblicata sia a `git` HEAD di `zed-industries/zed`, vedi STEP 5.9). Zoom con gesture pinch del
trackpad **non supportato**, verificato upstream: `gpui` non lega alcun protocollo di gesture
multi-touch (né `wp_pointer_gestures` su Wayland né `NSEvent.magnification` su macOS, cercato nell'
intero sorgente), su nessun backend — non risolvibile lato `rumble`. Lo zoom con scroll a due dita
(gesto diverso dal pinch) resta quello già gestito da `on_scroll_wheel` fin da STEP 5.

**Correzioni post-verifica dal vivo, seconda tornata** (stesso STEP): (1) la finestra restava sempre
grande quanto lo schermo, il tasto "Massimizza" cambiava solo la trasparenza — causa: il vero fullscreen
(prima correzione, sopra) blocca resize/drag in modo esclusivo, non quello che serve a una finestra
comunque "normale"; passato a `WindowBounds::Maximized` (`Window::zoom_window`/`is_maximized`, vero
`xdg_toplevel::set_maximized`), lo stesso meccanismo dei viewer Qt come Telegram — resta una finestra
di livello superiore ordinaria, ridimensionabile, solo visivamente a schermo intero. La dimensione di
ripristino (non massimizzato) è ora deliberatamente più piccola del display (75%), non identica come nel
bug — altrimenti massimizzato/ripristinato erano indistinguibili. (2) lo zoom (rotellina/scroll a due
dita) faceva crescere l'immagine da un angolo in alto a sinistra fisso invece che dal proprio centro,
spostando visibilmente il centro in basso a destra — `zoom_around_center` (nuova, testata) ricalcola
`pan` per tenere fermo il centro dell'immagine mentre lo zoom cambia.

**Correzioni post-verifica dal vivo, terza tornata**: (1) l'immagine restava spostata verso l'alto a
sinistra da massimizzata — stessa razza asincrona già isolata per il fullscreen (`Window::zoom()` è
comunque confermato dal compositor in modo asincrono), il flag `centered: bool` poteva calcolare la
centratura una volta sola contro dimensioni non ancora aggiornate. Cambiato modello: `pan` non è più una
posizione assoluta cacheata ma un offset dal centro del viewport (`pan_delta`), ricalcolato da zero a
ogni `render()` (`compute_pan`, sostituisce sia `centered_pan` sia `zoom_around_center`) — immune per
costruzione a qualunque tempistica, e tiene gratis il centro dell'immagine fermo durante lo zoom. (2)
la finestra non massimizzata non si poteva ridimensionare né spostare — mancavano le zone attive che
`window_decorations: Client` sposta in carico all'app. Riusato `gpui_component::window_border()` (lo
stesso meccanismo che `Root` già dà alla finestra principale) come wrapper diretto nel `render()` di
`ImageViewer`, senza passare a `Root` (romperebbe il riciclo `WindowHandle<ImageViewer>`); lo sfondo
scuro chiama `Window::start_window_move()` al mouse-down (stesso meccanismo di
`gpui_component::TitleBar`), un trascinamento sull'immagine invece resta panning via
`cx.stop_propagation()`.

**Correzione post-verifica dal vivo, quarta tornata — regressione**: rendere trascinabile *tutto* lo
sfondo (terza tornata) rompeva il click sui pulsanti minimizza/massimizza/chiudi, che vi erano
posizionati sopra — `start_window_move()` cattura il puntatore per la gestione interattiva del
compositor, che quindi non consegnava più il mouse-up al bottone. Area trascinabile ristretta a una
striscia superiore ([`TOP_BAR_HEIGHT`], poco più alta dei pulsanti), affiancata alla riga dei pulsanti
via flexbox invece di due elementi `absolute()` separati — così le due zone non possono mai sovrapporsi
geometricamente, invece di affidarsi all'ordine di stacking.

**Correzione post-verifica dal vivo, quinta tornata**: i pulsanti restavano comunque non cliccabili,
ma solo da massimizzata (da ripristinata funzionavano). Causa reale, diversa da quella ipotizzata:
`window_border()` calcola le zone di resize leggendo `Window::window_bounds().get_bounds()` — che per
`WindowBounds::Maximized` è **documentato** (e verificato nel sorgente,
`platform.rs`'s `WindowBounds::get_bounds`) restituire sempre la dimensione di *ripristino*, mai quella
reale a schermo intero. Da massimizzata quella dimensione (75% del display, la stessa scelta nella
seconda tornata) è più piccola di quella vera, quindi i click vicino ai bordi *reali* dello schermo —
esattamente dove stanno i pulsanti in alto a destra — venivano scambiati per un tentativo di resize.
Fix: `window_border()` avvolge il contenuto solo quando la finestra **non** è massimizzata
(`window.is_maximized()`) — ridimensionare trascinando i bordi non ha comunque senso da massimizzata
(su ogni sistema operativo bisogna prima ripristinare), quindi saltare il wrapper in quello stato non
costa nulla. 174 test totali (invariato in entrambe le ultime due correzioni, nessuna nuova logica pura
da testare), nessun nuovo warning clippy.

**Nota collaterale, non un bug di `rumble`**: alla chiusura del viewer appare nel log
`ERROR : window not found` (target vuoto). Verificato nel sorgente di `gpui` (`gpui_util-0.2.2/src/
util.rs`): è `ResultExt::log_err()` (livello `Error`, target dedotto dal percorso del file sorgente
cercando `"crates/"` — assente nel pacchetto scaricato da crates.io, da cui il target vuoto) chiamato
dal callback `on_request_frame` interno di `Window::new` (`window.rs:1017-1052`) quando un frame già
richiesto dal compositor arriva mentre la finestra sta venendo rimossa — una race innocua, gestita
correttamente da `gpui` stesso (nessun crash, nessuna perdita di stato), solo loggata più forte di
quanto meriterebbe. Non è prevenibile da `rumble` (è interna alle closure di `Window::new`, non
esposta come `Result` al chiamante); catturata nel nostro output solo perché `tracing-subscriber`
0.3 abilita di default il bridge verso il crate `log` (`tracing-log`, già nel lockfile).

### STEP 5.9 — Migrazione a `gpui`/`gpui-component` versione `git` — ✅ fatto, vedi
`STEP_5_9_gpui_git.md`. Promossa da "pianificata, non bloccante" a fatta subito dopo STEP 6b (invece
che prima di 6c come originariamente previsto solo come limite temporale) — le condizioni erano
cambiate (6b concluso, 6c è DSP-heavy e conviene farlo su una base `gpui` aggiornata) e l'utente ha
confermato l'intento con una sessione di grilling dedicata prima di procedere. `gpui`/`gpui-component`/
`gpui-component-assets` ora su `git` (nessun `rev =` — impossibile in pratica, vedi sotto — pin reale
affidato al `Cargo.lock` committato); nuova dipendenza diretta `gpui_platform` (necessaria per
`gpui_platform::application()`, la sostituzione di `gpui::Application::new()`, rimossa a monte).
**Percorso della migrazione, non lineare** (riassunto onesto, dettagli in `STEP_5_9_gpui_git.md`): fase
di ricerca API (sola lettura, sorgente vendorizzato vs. `git` HEAD) prima di toccare `Cargo.toml`, come
concordato — ha trovato solo poche rotture reali (`InputEvent::PressEnter` guadagna un campo `shift`,
`Dialog::confirm()` rimosso, `Entity::update` non più fallibile su handle forti, `ScrollHandle::
max_offset()` da `Size` a `Point`, `.focus()` guadagna un argomento `cx`) contro un'API sorprendentemente
stabile nel complesso. La parte imprevista è stata tutta a livello di *dipendenze*, non di codice
applicativo: pin `rev =` esplicito rivelatosi impossibile (limite di `[patch]` di Cargo — non può
sostituire una sorgente git con un'altra sorgente riferita allo stesso URL — combinato col fatto che
`gpui-component` referenzia `gpui`/`gpui-component-assets` al proprio interno senza `rev`, quindi Cargo
non riesce a unificare un nostro pin esplicito con quel riferimento fluttuante); toolchain del
devcontainer da alzare `1.93.1` → `1.95.0` (il `git` HEAD di `gpui` usa `std::hint::cold_path`,
stabilizzato solo lì — coincide esattamente con quanto richiesto dal `rust-toolchain.toml` di `gpui`
stesso); `clippy` mancante nell'immagine `1.95.0` (aggiunto esplicitamente nel `Dockerfile`); un panic a
runtime al primo avvio (`gpui_platform`'s `default = []` non abilita alcun backend Linux — nessun altro
nel grafo delle dipendenze lo fa per lui, dato che il riferimento di `gpui` a `gpui_platform` con le
feature `wayland`/`x11` è solo una *dev-dependency* di `gpui` stesso, che non si propaga a valle —
risolto richiedendo esplicitamente `features = ["wayland", "x11"]` sulla nostra dipendenza diretta).
**Verificato durante la migrazione** (non solo assunto): lo zoom con gesture pinch del trackpad
(nota aperta di STEP 5.8) **ora è supportato** — binding reali a `zwp_pointer_gesture_pinch_v1` su
Wayland e tracking dello scale su X11 in `gpui_linux`, più il selettore `magnifyWithEvent:` in
`gpui_macos` — un guadagno concreto di questa migrazione, non solo neutro; da ricollegare in `rumble`
in uno STEP futuro se il caso d'uso lo richiede (non fatto qui, fuori scope per un bump di dipendenza
puro). Confermato invece **ancora assente**: `write_to_clipboard` non offre ancora un mime immagine
reale su Linux (STEP 5.8 resta necessario), e il workaround emoji di `text_system.rs` non risulta
risolto (nota già riportata dall'utente, non riverificata di nuovo qui). Verifica cross-piattaforma
Windows/macOS: solo lettura sorgente (`gpui_windows`/`gpui_macos` esistono entrambi come backend
completi al commit scelto), nessuna build/compile-check automatica — non testabile in questo ambiente,
dichiarato onestamente. 214 test totali (invariati, nessuna nuova logica), clippy pulito (a parte
l'unico warning preesistente e non toccato).

### STEP 6 — Voce
- **6a** (in `librumble`) — ✅ fatto, vedi `librumble/porting/STEP_9.md`: `voice::VoiceSession`,
  framing pacchetti UDP + cripto OCB2 per-pacchetto + Opus, transport-agnostic come `Connection`
  (non possiede il socket — `rumble` chiama `encode_audio_frame`/`encode_ping`/`decode_packet`
  attorno alla propria `tokio::net::UdpSocket`). **Correzione di scope rispetto alla stesura
  originale**: il jitter buffer *non* è in `librumble` — non esiste in `libmumble`/`PORTING.md`,
  nel client originale vive accoppiato al clock del device di playback
  (`mumble/src/mumble/AudioOutputSpeech.cpp`, lato Qt) — resta quindi compito di 6b, sotto.
- **6b** (in `rumble`) — ✅ fatto, vedi `STEP_6b_percorso_voce_core.md`. Percorso voce *core*,
  l'obiettivo era sentirsi davvero — confermato dal vivo contro il server di test reale in entrambe le
  direzioni (l'utente ha sentito un altro client attraverso `rumble` e viceversa via PTT). Cinque
  fasi (`net::voice::VoicePath` + UDP in `drive_connection` con sorgente sintetica; jitter buffer +
  mixer + playback reali; cattura microfono + push-to-talk; indicatore "sta parlando" + suoni PTT +
  `NetEvent` restanti; rifiniture — deafen, `RUMBLE_PTT_KEY`), un commit ciascuna. Dipendenze
  approvate: `cpal = "=0.17.3"` (previsto) più `rtrb = "=0.3.4"` (ring SPSC lock-free per il confine
  realtime cattura/playback — promosso da transitivo, nessun nuovo crate nel grafo di build).
  Nessun binding globale per il tasto PTT: `gpui` 0.2.2 non ha API per scorciatoie globali, e
  **confermato dal vivo** che Wayland stesso non consegna eventi tastiera a una finestra senza
  focus (limite della piattaforma, non di `rumble`/`gpui`) — scorciatoie globali restano STEP 12.
  **Limiti noti accettati, entrambi dichiarati nel riepilogo**: l'invio via UDPTunnel-su-TCP non è
  possibile — `Connection::send_raw` richiede `M: prost::Message` mentre il payload del tunnel è
  byte grezzi, e `Connection` non espone `&mut S` (la *ricezione* via tunnel funziona invece
  gratis, resa visibile via `NetEvent::UdpStateChanged`). E nessun resampler: si richiede al device
  una config nativa a 48 kHz e si fallisce con un errore chiaro (le sample rate realmente
  supportate) se non la offre. 214 test totali (da 174), clippy pulito.
- **6c** (in `rumble`) — codice completo, vedi `STEP_6c_dsp_voce_aec_ns_agc.md`; **verifica dal vivo
  dell'AEC ancora pendente** (richiede altoparlanti reali + un secondo client, rimandata
  esplicitamente dall'utente a una sessione futura — tutto il resto è verificato dal vivo). Libreria
  DSP **corretta rispetto alla decisione originaria**: `webrtc-audio-processing` (bindings C++
  tonarino) è stata scartata leggendone il sorgente — nessun VAD (la voce nella README è obsoleta) e
  build nota-rotta su Windows (nessun ramo MSVC nel `build.rs` del crate `-sys`, issue upstream
  aperta dal 2023) — squalificante data la priorità cross-platform. Sostituita con `sonora`/
  `sonora-agc2` (Rust puro, CI copre Linux/macOS/Windows), dipendenza `git` pinnata a un `rev`
  esplicito (a differenza del caso `gpui` di STEP 5.9 — qui il pin esplicito funziona davvero, vedi
  la memoria di progetto). VAD reale (RNN-VAD di WebRTC via `sonora-agc2`) + modo di trasmissione
  `RUMBLE_TRANSMIT_MODE` (`ptt`/`voice`/`continuous`); NS+AGC sul percorso di cattura, deliberatamente
  in due stadi separati (non una pipeline unica) — un bug reale trovato dal vivo (l'AGC prima del VAD
  causava pumping/falsi positivi durante il silenzio, suggerito e confermato con l'utente) è stato
  corretto applicando il guadagno solo ai frame effettivamente trasmessi; AEC acceso di default
  (`RUMBLE_AEC=off` per disattivarlo). 231 test, clippy pulito.

### STEP 7 — Talking UI — ✅ fatto (vedi `STEP_7_talking_ui.md`)
Finestra minimale, singleton, apribile/disattivabile da un nuovo menu "Impostazioni" (prima voce
applicativa mai aggiunta a `rumble` — `ui::app_menu`, con `gpui_component::menu::AppMenuBar` come
fallback in-finestra dato che il menu OS nativo di `gpui` non renderizza nulla su Linux): mostra solo
gli utenti del canale corrente che stanno effettivamente parlando in questo momento (deciso con
l'utente, stesso "decluttering" dell'originale — non l'intero roster del canale). Stato on/off
persistito per la prima volta in `rumble` (`state::SettingsStore`, TOML). `WindowKind` per la
finestra, due round: `PopUp` (primo tentativo, always-on-top reale solo su macOS/Windows per
sorgente, nessun effetto su Wayland) sostituito con `Floating` dopo che l'utente ha verificato dal
vivo che non restava sopra nemmeno alla finestra principale — `Floating` usa `xdg_toplevel::set_parent`
(richiesta *core* di `xdg_shell`, non un'estensione wlr) verso la finestra col focus, confermato dal
vivo che ora la Talking UI resta sopra alla finestra principale. **Non** resta invece sopra alle
finestre di *altre* applicazioni su Wayland/Mutter: verificato con `wayland-info` che il compositor non
annuncia `zwlr_layer_shell_v1` (l'unica estensione che darebbe stacking sopra-tutto), e che l'originale
Qt ha lo stesso identico limite sulla stessa sessione (confermato dall'utente stesso) — limite di
piattaforma permanente, non uno scarto di `rumble`, chiuso come problema aperto non rincorribile da
codice applicativo. Quattro correzioni reali dopo verifica dal vivo: il cambio `PopUp`→`Floating`
appena descritto, chrome/drag/chiusura mancanti sulla Talking UI (stesso errore già corretto in STEP
5.8 per `ui::image_viewer`), ordine delle label nella title bar principale, e un bug preesistente (mai
notato prima) per cui chiudere la finestra principale non terminava l'app se una finestra secondaria
qualunque (Talking UI o `ui::image_viewer`) era ancora aperta — corretto una sola volta in `main.rs`
(`cx.on_window_closed` + confronto sull'id della finestra principale), non finestra per finestra. 239
test (da 231), clippy pulito.

### STEP 7.1 — Setup iniziale identità e canali audio, manopole DSP — inserito via `/grill-me`
Step intermedio non pianificato in origine, aperto durante il grilling di apertura di STEP 8: la scelta
se includere già un picker di identità nel form "aggiungi preferito" ha fatto emergere che né la gestione
identità (backend pronto da STEP 3, mai collegato a una UI) né la selezione dispositivo audio (STEP 9
originario) esistono ancora, e che gli env-var temporanei di STEP 6c (`RUMBLE_TRANSMIT_MODE`,
`RUMBLE_VAD_THRESHOLD`, `RUMBLE_AEC`, `RUMBLE_PTT_KEY`) restano l'unico modo di configurare la pipeline
DSP. STEP 8 resta in sospeso fino al completamento di questo step; anticipa parte dello scope originale
di STEP 9 (selezione dispositivi audio) — quella parte non va ripetuta quando si affronterà STEP 9.

- **Identità**: auto-generazione silenziosa di un'identità al primo avvio se `IdentityStore::list()` è
  vuota — mirror esatto del `CertWizard::generateNewCert()` silenzioso dell'originale (`main.cpp`), non
  un wizard forzato. Nuova pagina "Identità" nelle impostazioni: crea, seleziona come attiva (persistita,
  usata di default una volta che STEP 8 avrà un flusso di connessione reale), importa dal backup del
  client originale (`identity::mumble_compat`, già pronto da STEP 3), elimina.
- **Dispositivi audio**: nuovo `audio::AudioController` (sostituisce la tupla `VoiceIo`+`VoiceEndpoints`
  che `main.rs` teneva finora) con `set_input_device`/`set_output_device` — riapre solo lo stream `cpal`
  interessato e inietta il nuovo capo dell'anello `rtrb` dentro l'`Arc<Mutex<VoiceEndpoints>>` già
  condiviso col thread di rete (STEP 6b), che non nota nulla. Pagina "Dispositivi audio": due dropdown
  Input/Output popolati da `cpal`, con "Predefinito di sistema", persistiti come stringhe nome-dispositivo.
  **Limite accettato e dichiarato**: se il nuovo dispositivo di output ha un conteggio canali diverso dal
  precedente, il `Mixer` della connessione attiva resta dimensionato su quello vecchio finché non si
  riconnette (nessun ricalcolo a caldo del conteggio canali) — degrado silenzioso dell'audio, non un
  crash, stessa categoria di limite accettato del "nessun resampler" di STEP 6b.
- **Manopole DSP**: pagina "Voce" — trasmissione (radio PTT/Voice-activation/Continuous + campo tasto PTT
  + slider soglia VAD, sostituiscono gli env-var), cancellazione eco on/off, soppressione rumore
  (dropdown Off/Low/Moderate/High/VeryHigh, mai esposta finora — hardcoded High), controllo guadagno
  automatico on/off + slider guadagno massimo (mai esposto finora). Applicate **a caldo**, non solo dal
  prossimo riavvio.
- **Applicazione a caldo, senza `Arc<Mutex<VoiceOptions>>`**: `net::voice::VoiceOptions` resta un valore
  semplice (`Copy`), passato per canale come le altre `ConnectionCommand`/`NetCommand` già esistenti
  invece che condiviso — `NetCommand::UpdateVoiceOptions` aggiorna la variabile locale che
  `command_loop` usa per ogni nuova connessione, `ConnectionCommand::UpdateVoiceOptions` raggiunge la
  connessione attiva (se c'è) esattamente come `SetPushToTalk` già fa oggi, ricostruendo `DspStage`/i
  campi di `VoicePath` sul posto. L'unico `Arc<Mutex<_>>` del percorso voce resta quello di
  `VoiceEndpoints` (STEP 6b, condiviso realmente fra il thread `cpal` e quello di rete con lifetime
  imprevedibile — il caso legittimo per `Arc` in Rust) — non toccato da questo step.
- **UI**: nuova voce "Impostazioni..." nel menu "Impostazioni" esistente (sopra al toggle "Talking UI",
  invariato), apre una finestra singleton (stesso pattern `WindowHandle` riciclabile di
  `ui::image_viewer`) basata su `gpui_component::setting::Settings` (sidebar a pagine + ricerca inclusa,
  mai usato prima in questo progetto — pensato apposta per questo caso).
- Persistenza: estende `state::settings::SettingsStore` esistente (TOML, save-on-change), stesso pattern
  di STEP 7.

### STEP 7.2 — Conversione stringhe UI italiane in inglese
- Convertite in inglese tutte le stringhe italiane rimaste in `ui/` (titoli pagina/gruppo/campo,
  etichette bottoni, messaggi di errore, tooltip, testo dialog) in `settings.rs` (STEP 7.1),
  `talking_ui.rs` e `app_menu.rs` (STEP 7), `chat.rs` (dialog conferma link esterno, STEP 5.2) — nessun
  cambio di comportamento, nessun test aggiunto/rimosso (244 invariati), solo assert già presenti su
  quelle stringhe da aggiornare se ce n'erano (nessuna trovata).
- Aggiunti nome ed email opzionali alla generazione identità, mirror del `CertWizard` originale
  (`SelfSignedCertificate.cpp`/`Cert.cpp`): `identity::generate_identity` prende ora un secondo
  parametro `CertificateSubject { common_name, email }`, separato da `label` (che resta il nome
  bookkeeping lato rumble, mai scritto nel certificato). Common Name vuoto/assente ricade su
  `"Mumble User"` come l'originale; email non vuota (dopo trim) finisce come `subjectAltName`
  RFC822 (`rcgen::SanType::Rfc822Name`), validata prima con una funzione dedicata che replica
  `(^$)|((.+)@(.+))` — un errore chiaro (`IdentityError::InvalidEmail`) invece di un errore rcgen
  opaco. Aggiornati tutti i call site (`IdentityStore::generate`, i due usi in `main.rs`, i test in
  `pkcs12.rs`/`client_cert_tls.rs`). Bottone "Create new identity" in `ui/settings.rs` ora apre un
  dialog (`window.open_dialog`, stesso pattern di `chat.rs::handle_link_click`) con due `Input`
  opzionali (Name/Email) prima di generare. Aggiunta `x509-parser` come dev-dependency (già
  risolta transitivamente via `p12-keystore`, nessun nuovo crate nel grafo) per ispezionare CN/SAN
  nei test. Test: 8 nuovi in `identity::generate` (CN di default, CN esplicito, SAN assente/presente,
  email invalida rifiutata prima di rcgen) — 249 totali, tutti verdi; clippy pulito (solo il warning
  preesistente su `CodeBlock`).
- Aggiunto un secondo bottone "Import from file..." nella pagina Identità, accanto a "Import from
  Mumble backup" (che resta limitato all'unico percorso auto-rilevato da `find_official_backup()`):
  apre il file picker nativo di `gpui` (`cx.prompt_for_paths`, stesso portale XDG già usato da
  `ui::image_actions` per il salvataggio — `PathPromptOptions` in questa versione di `gpui` non ha un
  filtro estensione, quindi accetta qualunque file; `identity::pkcs12::read` fallisce comunque in modo
  pulito su un file non-PKCS12, degrado accettato). Mirror di `CertWizard::on_qpbImportFile_clicked`
  dell'originale (`mumble/src/mumble/Cert.cpp`): solo PKCS#12, nessun percorso PEM esiste né lì né in
  `rumble`. Riusa `identity::import_official_backup` già esistente (non specifico al backup
  auto-rilevato, solo finora mai chiamato con un path arbitrario) provando prima la password vuota
  (stessa convenzione del bottone backup), e solo se fallisce apre un dialog di richiesta password
  (stesso pattern `window.open_dialog` di "Create new identity"/`chat.rs::handle_link_click`) per
  riprovare una volta. Nuova label auto-generata `imported-<nome file>` (funzione pura
  `default_label_for_path`, testata). Nessuna logica non-UI nuova a parte quella funzione — il resto è
  wiring UI sopra funzioni già testate in `mumble_compat.rs`/`pkcs12.rs`. Test: 3 nuovi in
  `ui::settings` (default_label_for_path) — 252 totali, tutti verdi; clippy pulito (solo il warning
  preesistente su `CodeBlock`).
- Sostituito il campo di testo libero "Push-to-talk key" (`SettingField::input`, un `String` digitato a
  mano — error-prone, nessuna validazione, nessun supporto modificatori) con un vero widget di
  cattura: nuovo modulo riusabile `ui::keystroke_capture` (`KeystrokeCapture`, un `Entity` con proprio
  `FocusHandle`) — bottone "Record" -> focus + `App::intercept_keystrokes`, il primo tasto non-Escape
  intercettato (con i suoi `Keystroke.modifiers` correnti) diventa la combinazione catturata, "Esc"
  annulla e ripristina il valore precedente; una sottoscrizione `on_focus_out` permanente (registrata
  una sola volta alla creazione, non per sessione di recording) annulla la registrazione anche se il
  focus si sposta altrove senza premere nulla — altrimenti l'intercettazione (che è globale
  all'app, non delimitata dal focus) resterebbe agganciata per sempre e dirotterebbe ogni tasto
  futuro in qualunque finestra. Nessuna registrazione multi-tasto/sequenza (a differenza del
  `keystroke_input.rs` di Zed usato come sola riferimento tecnico, mai vendorizzato): un solo
  tasto+modificatori, esattamente quanto serve al PTT. Nuova rappresentazione su disco:
  `state::KeyCombo { key: String, modifiers: gpui::Modifiers }` (modulo dedicato `state::key_combo`,
  non dentro `settings.rs`, perché la futura pagina Shortcuts ne conterrà più d'una) — `gpui::Modifiers`
  riusato così com'è (già `Serialize`/`Deserialize` con `#[serde(default)]` per campo). `Settings::
  ptt_key` passa da `String` a `KeyCombo` (un file `settings.toml` pre-STEP-7.2 con il vecchio formato
  stringa fallisce il parse e ricade sui default, stesso degrado già esistente per qualunque file
  corrotto). `RumbleWindow::on_key_down`/`on_key_up` confrontano ora `KeyCombo::matches` (tasto
  case-insensitive + uguaglianza esatta dei modificatori) invece del solo nome tasto — il caso senza
  modificatori (default STEP 7.1, `"f8"`) si comporta esattamente come prima. Limite noto e documentato
  inline: se la combinazione ha modificatori e l'utente rilascia il modificatore prima del tasto
  principale, il key-up non fa più match e il PTT può restare "agganciato" finché il tasto non viene
  ripremuto e rilasciato — non risolto (richiederebbe uno stato "PTT attivo" che questa finestra non
  tiene già), il caso senza modificatori non ne soffre. Testato ciò che è puro: `state::key_combo`
  (default, match case-insensitive, match rifiuta modificatori diversi/mancanti, round-trip TOML) e
  `ui::keystroke_capture::format_combo` (formattazione leggibile, "Not set", ordine modificatori
  fisso, tasto singolo maiuscolo, tasti simbolo invariati, label piattaforma per `platform`) — la
  registrazione vera e propria (focus/intercept) non è testata, stesso esonero dichiarato di ogni
  altro widget `gpui` in questo progetto. Test: 15 nuovi (6 in `state::key_combo`, 6 in
  `ui::keystroke_capture`, 3 aggiornati in `state::settings` per il nuovo tipo più 1 nuovo per un
  combo con modificatori) — 264 totali, tutti verdi; clippy pulito (solo il warning preesistente su
  `CodeBlock`).
- Spostato il campo di cattura push-to-talk dalla pagina "Voice" a una nuova pagina "Shortcuts"
  dedicata nelle impostazioni (`ui/settings.rs`), mirror della struttura del client Mumble originale
  (`MainWindow.cpp`/`GlobalShortcut.cpp`: `GlobalShortcutType::PushToTalk` è registrato tramite lo
  stesso meccanismo generale di ogni altra azione bindabile, su una pagina "Shortcuts" separata —
  la pagina "Audio" lì non ha alcun campo di key-binding). `rumble` non ha ancora un framework
  generale di shortcut per-azione (mute/deafen restano solo da toolbar, non bindabili) — la nuova
  pagina contiene per ora solo l'unico binding già esistente, il widget `KeystrokeCapture` riusato
  così com'è (nessuna modifica alla sua API né a `state::key_combo`/al matching in
  `RumbleWindow::on_key_down`/`on_key_up` di `main.rs`, verificato a lettura). Nuova icona
  vendorizzata `keyboard.svg` (stile Lucide, nessuna variante `IconName` copre il concetto
  tastiera/scorciatoie, verificato sull'enum completo) in `crates/rumble/assets/icons/rumble/`.
  Nessuna logica non-UI nuova, solo riorganizzazione di pagina più riuso del widget già testato
  dall'agente precedente — 264 test invariati, tutti verdi; clippy pulito (solo il warning
  preesistente su `CodeBlock`).
- Reso configurabile il margine del jitter buffer ricezione, mirror di `Settings::iJitterBufferSize`
  dell'originale (slider 1-5 in unità 10ms, `AudioOutput.ui:232-259`, che nell'originale floora solo il
  *minimo* del jitter buffer adattivo di Speex — `AudioOutputSpeech.cpp:134-136`). Il jitter buffer di
  `rumble` è un'implementazione custom (non Speex, `audio::jitter::JitterBuffer`): `JitterConfig` ha ora
  un costruttore `new(target_samples)` (il `Default` resta `JITTER_TARGET_SAMPLES`, 40ms, invariato)
  che fissa solo il target *iniziale* — l'adattamento su underrun (`fill_residual`, già esistente)
  resta identico, capped a `JITTER_MAX_TARGET_SAMPLES`. Nuovo campo `VoiceOptions::
  jitter_buffer_margin_ms: u32` (default 40, range 10-50 come l'originale) — letto solo da
  `VoicePath::start` (nuova connessione), deliberatamente ignorato da `VoicePath::update_options`: a
  differenza di `dsp`/`vad` (rebuild a costo zero) il jitter buffer è stato per-connessione a lungo
  termine, nessun "rebuild da zero" sensato a metà chiamata — stesso precedente "si applica dalla
  prossima connessione" già accettato per il mismatch di canali di `AudioController::
  set_output_device` (STEP 7.1). Persiste dentro `Settings::voice_options` esistente (nessun setter
  dedicato, stesso pattern di `aec_enabled`/`ns_level`/`agc_max_gain_db`: un solo `set_voice_options`
  per tutti i campi DSP). Nuovo campo `NumberInput` "Jitter buffer margin (ms)" nella pagina "Voice"
  (`ui/settings.rs`, nuovo gruppo "Receive buffering", 10-50ms passo 10), che persiste e invia
  comunque l'update a `net_bridge` come ogni altro campo (arriva a `update_options`, che lo ignora
  silenziosamente su una connessione già attiva — commento inline a spiegarlo). Test: 1 nuovo in
  `audio::jitter` (target iniziale custom onorato da `JitterConfig::new`), 2 aggiornati in
  `state::settings` (default 40ms, persistenza tramite `voice_options`) — 265 totali, tutti verdi;
  clippy pulito (solo il warning preesistente su `CodeBlock`).
- Esposti i tre preset qualità/latenza del client originale (`AudioWizard::on_qrbQualityLow/Balanced/
  Ultra_clicked`, sola lettura, `AudioWizard.cpp:742-764`: Low 16000bps/60ms, Balanced 40000bps/20ms —
  il comportamento hardcoded finora —, Ultra 72000bps/10ms) più `Custom` (bitrate/durata frame liberi) e
  il checkbox "Allow low delay mode" (default on, `AudioInput.cpp:228-246`: sposta l'`Encoder` da
  Voip/Audio a RESTRICTED_LOWDELAY solo sopra i 64000bps). Nuovo `net::voice::QualityPreset`
  (`Serialize`/`Deserialize` come `TransmitMode`/`NsLevel`) e quattro campi su `VoiceOptions`
  (`quality_preset`, `custom_bitrate_bps`, `custom_frame_duration_ms`, `low_delay_mode`), persistiti
  dentro `Settings::voice_options` esistente senza setter dedicato (stesso pattern di
  `jitter_buffer_margin_ms`). Pacchettizzazione variabile lato invio: `VoicePath::drain_capture` non
  spedisce più un pacchetto per ogni chunk `FRAME_SAMPLES` (20ms) da `CaptureDrain`/`DspStage` (che
  restano invariati, sempre a grana fissa 20ms — `suppress_noise`/`apply_gain` hanno un
  `debug_assert!` su quella lunghezza) ma accumula i chunk già passati da DSP in un nuovo buffer
  `VoicePath::packet_acc`, da cui estrae fette esatte da `packet_samples` (la durata pacchetto della
  connessione): un multiplo intero della grana 20ms per Low (tre chunk -> un pacchetto da 60ms) o un suo
  divisore per Ultra (un chunk -> due pacchetti da 10ms) — stesso meccanismo generico per qualunque
  valore Custom valido per Opus (10/20/40/60ms; 30/50ms non sono dimensioni frame Opus valide, normalizzati
  al più vicino da `normalize_frame_duration_ms`). Il terminator di fine PTT ora fa il padding fino
  all'intera durata pacchetto (non più fissa a 20ms): sia l'eventuale coda <20ms di `capture_drain` sia
  quanto resta in `packet_acc` vengono azzerati fino a `packet_samples` e spediti come un solo pacchetto
  terminatore. `frame_number` avanza ora di `VoicePath::frame_number_step` (derivato dalla durata
  pacchetto in decimi di secondo) invece della costante fissa `audio::FRAME_NUMBER_STEP`, che diventa
  `#[cfg(test)]` (non più letta da alcun path di produzione). **Deviazione dichiarata dal brief, poi
  parzialmente risolta**: bitrate/preset dovrebbero applicarsi a caldo come le altre manopole DSP di
  STEP 7.1, ma inizialmente `mumble_client::voice::VoiceSession` (sola lettura,
  `librumble/crates/mumble-client/src/voice.rs`) possedeva il suo `Encoder` come campo privato senza
  alcun accessor — confermato leggendo il sorgente, non un'assunzione. **Aggiornamento**: su richiesta
  esplicita (handoff a un agente dedicato lato `librumble`, lavoro parallelo dell'utente), `librumble` ha
  aggiunto `VoiceSession::set_encoder_bitrate`/`set_encoder_preset` (due pass-through mirati verso
  `Encoder::set_bitrate`/`set_preset`, non un accessor grezzo — coerente col precedente già in quel file
  per `VoiceCryptState`, mai esposto grezzo). Verificato (non solo dichiarato) indipendente dallo stato
  crypto OCB2: `crypt`/`encoder`/`decoders` sono campi indipendenti in `VoiceSession`, e un nuovo test
  lato `librumble` cambia bitrate+preset a metà sessione confermando che l'IV di cifratura resta intatto
  e che un frame codificato dopo il cambio si decifra/decodifica ancora — la preoccupazione originale sul
  nonce OCB2 riguardava solo la ricostruzione *dell'intera sessione*, mai la mutazione in-place
  dell'encoder. `VoicePath::update_options` ora chiama entrambi i nuovi metodi: bitrate/preset (e quindi
  la scelta Voip/Audio/LowDelay) **si applicano a caldo**, anche a chiamata in corso. **Resta non
  applicabile a caldo, per un motivo diverso e non risolvibile da `librumble`**: `custom_frame_duration_ms`
  (durata pacchetto/pacchettizzazione) — non è mai stato un limite dell'`Encoder`, guida solo la
  contabilità propria di `VoicePath` (`packet_samples`/`frame_number_step`, calcolati una volta in
  `start` e usati per accumulare `packet_acc`); cambiarla a metà chiamata richiede che `VoicePath` stesso
  sappia ri-derivare quei valori e ri-affettare quanto già accumulato alla vecchia durata — un redesign
  di `VoicePath`, non un accessor mancante. Effetto pratico dichiarato: passare da Low a Ultra a caldo
  cambia bitrate/application-mode subito ma i pacchetti restano alla durata precedente (es. 60ms) fino
  alla riconnessione, non ai 10ms che Ultra prevede. Nuovo test di integrazione
  (`update_options_hot_applies_bitrate_and_preset_without_breaking_encoding`, un vero round-trip
  client→server) prova che l'encoder resta funzionante dopo il cambio a metà sessione, non solo che il
  wiring compila. Nuovo gruppo "Quality & latency" nella pagina
  "Voice" (`ui/settings.rs`): dropdown preset, due `NumberInput` bitrate/durata frame (sempre visibili,
  stesso precedente "always show" del campo soglia VAD — significativi solo sotto `Custom`, le altre
  preset li sovrascrivono silenziosamente) e uno switch per "Allow low delay mode". Test: 10 nuovi in
  `net::voice` (funzioni pure `effective_bitrate_and_frame_ms`/`resolved_preset` per i tre preset fissi,
  `Custom`, normalizzazione 30/50ms; wiring bitrate/preset su un `Encoder` reale via `bitrate()`/
  `preset()` di `codec.rs`; pacchettizzazione Low/Ultra in `drain_capture`, incluso il padding del
  terminatore; `frame_number_step` verificato con un vero `send_frame`; `update_options` verificato
  a non toccare la pacchettizzazione), 2 aggiornati in `state::settings` — 275 totali, tutti verdi;
  clippy pulito (solo il warning preesistente su `CodeBlock`).

- Esposta la selezione del backend audio (l'"host" `cpal`), cross-platform, senza aggiungere JACK
  (rifiutato esplicitamente dal proprietario del progetto — superato da PipeWire sul Linux moderno,
  già raggiunto in modo trasparente dall'host ALSA esistente di `cpal` tramite i plugin di
  compatibilità `pipewire-alsa`/`pulseaudio-alsa`; nessun host PipeWire/PulseAudio separato esiste in
  `cpal` 0.17.3 su Linux, solo Alsa — nessuna nuova dipendenza/feature aggiunta). `audio::device`
  guadagna `available_host_names()` (da `cpal::available_hosts()`) e `resolve_host(Option<&str>)`
  (`None` = host predefinito/unico, altrimenti cerca per nome tra gli host disponibili — un nome non
  trovato è un `AudioError::HostNotFound` esplicito, mai una sostituzione silenziosa, stesso principio
  già applicato al lookup dispositivo per nome); tutte le funzioni di enumerazione/lookup dispositivo
  (`list_input_device_names`, `list_output_device_names`, `input_device_by_name`,
  `output_device_by_name`, `default_input_device`, `default_output_device`) prendono ora un
  `&cpal::Host` esplicito invece di chiamare sempre `cpal::default_host()` — tutti i call site
  aggiornati (`audio::AudioController`, `ui::settings`; `audio::capture`/`audio::playback` prendevano
  già un `cpal::Device` concreto, nessuna modifica lì). `Settings::audio_backend: Option<String>`
  (stesso pattern "`None` = predefinito" di `input_device`/`output_device`, STEP 7.1). `AudioController`
  guadagna `host_name` e `set_backend()` (nuovo metodo: risolve l'host, riapre *entrambi* gli stream
  sui nomi dispositivo correnti — o il default del nuovo host se assenti — solo dopo aver risolto
  entrambi i dispositivi con successo, per non lasciare uno stream sul vecchio host e l'altro sul
  nuovo in caso di fallimento a metà); `set_input_device`/`set_output_device` ririsolvono l'host da
  `host_name` a ogni chiamata invece di tenerne una copia in cache (stesso principio "niente handle
  vivo cache-ato" già scelto per `Arc<Mutex<VoiceEndpoints>>` vs. `VoiceOptions` in STEP 7.1). UI: nuovo
  dropdown "Backend" nella pagina "Audio Devices" (`ui/settings.rs`), sopra Input/Output — cambiarlo
  aggiorna dal vivo le liste dispositivo di entrambi i dropdown (interrogate sull'host appena
  selezionato) e applica a caldo via `AudioController::set_backend` come i dispositivi. Non nascosto
  quando `available_hosts()` ha una sola voce (Linux/Windows/macOS oggi): il widget dropdown di
  `gpui-component` è un bottone con caret e popup-menu, non un `<select>` nativo — verificato nel
  sorgente vendorizzato (`crates/ui/src/setting/fields/dropdown.rs`) che rende bene anche con una sola
  opzione, nessun caso "rotto" da evitare. Testato: `resolve_host`/`available_host_names` (unica parte
  di questo modulo che non tocca un device reale — costruisce/enumera solo `cpal::Host`), inclusi il
  round-trip di ogni host disponibile e il rifiuto esplicito di un nome inventato; il resto (apertura
  stream reale su un host) resta untestable in questo ambiente per lo stesso motivo già dichiarato per
  ogni altro codice `cpal` del progetto (nessun device audio nel devcontainer). 278 test totali (da
  275), clippy pulito (solo il warning preesistente su `CodeBlock`).
- Aggiunto il loopback locale ("echo test"), mirror di `Settings::LoopMode::Local` +
  `dPacketLoss`/`dMaxPacketDelay` (`mumble/src/mumble/Audio.cpp`'s `LoopUser`): sente il proprio
  microfono già passato per NS/AGC (stesso segnale che verrebbe altrimenti inviato), con perdita/ritardo
  di pacchetto simulati opzionali. **Deliberatamente indipendente dalla connessione** (nuovo modulo
  `audio::loopback`, nessuna dipendenza da `net::`): pilotato da un proprio timer dentro
  `net::bridge::command_loop` (che gira per tutta la vita dell'app, non solo a connessione attiva) invece
  che dentro `drive_connection`'s `voice_pump_timer` — l'unico modo per farlo funzionare anche senza
  server, come richiesto (Settings, o un futuro wizard). **Riusa `audio::jitter::JitterBuffer` invece di
  reimplementare il riordino**: ogni frame DSP'd viene tenuto in una piccola coda di consegna fino al suo
  "arrivo virtuale" jitterato, poi spinto nel jitter buffer sotto una sessione sintetica fissa — stessa
  macchina di riordino/underrun/talk-spurt che un vero speaker remoto già esercita. Decisioni di
  drop/delay pure e testabili (`audio::loopback::decide::is_dropped`/`jittered_delay_ms`), producendo il
  campione uniforme via `rand` in produzione (nuova dipendenza diretta, ma già presente transitivamente a
  `0.10.2` via `p12-keystore`/`rodio` — manifest-only promotion, nessun crate nuovo nel grafo di build) e
  via un LCG seedato nei test (pattern già stabilito in `audio::dsp`). **Conflitto reale gestito**: loop
  locale e voce di una connessione attiva condividerebbero lo stesso ring di cattura/riproduzione (un solo
  consumer/producer `rtrb` ciascuno) — mutuamente esclusivi via nuovo `ConnectionCommand::
  SetLoopbackEnabled`, che sospende sia l'invio sia il render in ricezione di `drive_connection` finché il
  loopback è attivo (trade-off dichiarato: nessun audio remoto udibile durante un test echo, piccola
  finestra di transizione al toggle — vedi il commento su quella variante). `state::settings::Settings`
  guadagna `loopback_options` (persistito, stesso pattern di `voice_options` ma con setter dedicato). UI:
  nuovo gruppo "Loopback test" nella pagina "Voice" (switch + due `NumberInput` percentuale/ms, range
  identici agli slider originali `qsPacketLoss`/`qsPacketDelay`, disabilitati finché il loop è spento).
  **Nota**: il widget VU-meter menzionato nel brief (`ui/vu_meter.rs`) non esiste ancora in questo
  repository — sezione senza indicatore visivo live, da aggiungere quando quel widget atterra. Test: 8
  nuovi in `audio::loopback` (loss/delay pure a 0%/100%/tasso statistico su larga N, delay mai oltre il
  massimo, due test di integrazione su `LoopbackController::tick` con perdita piena/nulla), 2 in
  `state::settings` — 287 totali (da 278), clippy pulito (solo il warning preesistente su `CodeBlock`).
- Aggiunto un wizard forzato di setup audio al primo avvio, mirror di `AudioWizard::exec()` in
  `main.cpp:844-849` (bloccante, seguito da `audioWizardShown = true` incondizionato, indipendente
  dall'esito). Nuovo modulo `ui::audio_wizard`: quattro schermate minime (Welcome, Devices, Test, Done),
  non una riapertura della finestra Settings — la schermata Devices riusa i tre helper dropdown già
  esistenti in `ui::settings` (resi `pub(crate)`) più `AudioController::set_backend/set_input_device/
  set_output_device`; la schermata Test riusa il percorso di loopback ("echo test") di STEP 7.2 via
  `NetworkBridge::set_loopback_options`, attivato solo per la durata della schermata e ripristinato al
  valore persistito precedente su qualunque via di uscita (Back, Next, o chiusura finestra). **Nessun
  VU-meter**: il widget non esiste ancora in questo repository (nota aperta lasciata esplicitamente
  dall'agente del loopback) e costruirlo avrebbe richiesto nuova plumbing cross-thread per riportare un
  livello audio alla UI (l'anello di cattura è di proprietà esclusiva del thread di rete) — fuori scope
  per un "thin wizard shell", stesso limite già dichiarato lì. Rilevamento primo avvio:
  `SettingsStore::had_existing_config()` (nuovo, distingue "file letto da disco" da "caduto sui default
  perché il file non esisteva/era corrotto") — deliberatamente più grezzo del `configVersion` originale
  (non distingue "assente" da "corrotto"), ma evita di far ripartire il wizard per un `settings.toml`
  pre-STEP-7.2 che semplicemente precede il nuovo campo `audio_wizard_shown` (stesso pattern
  `#[serde(default)]` a livello di contenitore). Finestra `WindowKind::Dialog` (non `Floating` come la
  Talking UI): verificato nel sorgente di `gpui_linux` che su Wayland blocca davvero l'input alla
  finestra padre (`xdg_dialog_v1::set_modal` + `add_child(.., blocking=true)`) e su X11 imposta
  `WM_TRANSIENT_FOR`/`_NET_WM_WINDOW_TYPE_DIALOG` — stessa race di parenting-su-focus già accettata e
  documentata per la Talking UI, non nuova. Test: 5 nuovi in `state::settings`
  (`had_existing_config` in tutte le combinazioni file-assente/corrotto/pre-esistente-senza-il-campo,
  persistenza di `audio_wizard_shown`), 3 in `ui::audio_wizard` (transizioni pure fra schermate
  Welcome→Devices→Test→Done e viceversa) — 295 totali (da 287), clippy pulito (solo il warning
  preesistente su `CodeBlock`). Non testato con `gpui::TestAppContext` il click-through reale delle
  schermate: valutato ma scartato, a differenza del compose box di `ui::chat` i bottoni Next/Back/Finish
  sono `Button` (widget composito `gpui-component`), che non espone `.debug_selector()` come i `div()`
  grezzi — avrebbe richiesto avvolgere ogni bottone in un `div()` extra solo per un test usa-e-getta, non
  proporzionato allo scope residuo di questo STEP.
- Aggiunto il widget VU-meter/VAD lasciato in sospeso dai due bullet precedenti (loopback e audio wizard),
  mirror degli `AudioBar` del client originale (`mumble/src/mumble/AudioStats.h/.cpp` + `AudioWizard.cpp`,
  sola lettura): due barre colorate — livello mic grezzo (blu/verde/rosso sotto-soglia/normale/clipping,
  soglie fisse dichiarate come semplificazione — `rumble` non ha uno slider "min loudness" separato come
  l'originale) e attività vocale VAD (rosso/giallo/verde sotto/vicino/sopra la soglia VAD live, marker
  posizionato sul valore corrente dello slider "Voice activation threshold" della stessa pagina),
  entrambe con peak-hold decadente (mic, ~1s) via nuovo tipo puro `ui::vu_meter::PeakHold`. **Plumbing
  cross-thread nuova**: nessuna esposizione di stato live dal thread di rete alla UI esisteva prima di
  questo STEP — nuovo modulo `audio::meter` (`LevelStats`, atomici `AtomicU32`/`AtomicBool` con bit
  pattern `f32`, non `Arc<Mutex<_>>`: motivato nel doc di modulo, stesso principio "canale per eventi,
  atomico per l'ultimo valore" già stabilito per `VoiceOptions` ma applicato al caso opposto — un lettore
  che vuole sempre e solo il valore più recente senza mai bloccare lo scrittore). Pubblicato da
  `net::voice::VoicePath::drain_capture`/`should_transmit` (livello mic post-NS pre-AGC, sempre; probabilità
  VAD solo sotto `TransmitMode::Voice`, esplicitamente azzerata a `None` — non a un valore stantio — appena
  si passa a `Ptt`/`Continuous`, sia in `start` che in `update_options`) e da
  `audio::loopback::LoopbackController` (stesso livello mic, VAD sempre `None` — il loopback non ha alcun
  concetto di VAD). `audio::AudioController` possiede l'`Arc<LevelStats>` (nuovo accessor `level_stats()`,
  stesso pattern di `endpoints()`) e lo inietta in `NetworkBridge::spawn`, che lo normalizza da `Option` a
  un `Arc` sempre presente (fallback innocuo se non c'è alcun device audio) prima di passarlo a valle.
  **Refactor incidentale**: `drive_connection` superava il limite clippy di 7 argomenti una volta aggiunto
  `level_stats` — nuovo `struct AudioHandles` (privato a `net::bridge`) raggruppa `endpoints`/`level_stats`
  (sempre passati insieme, stessa provenienza) invece di sopprimere il lint. UI: nuovo widget riusabile
  `ui::vu_meter::VuMeter` (un `Entity` con proprio loop di polling `cx.spawn` + `cx.background_executor().
  timer(20ms)` + `cx.notify()`, stesso pattern già usato da `gpui-component`'s `Progress` per la propria
  animazione — non esisteva alcun precedente "polling a timer" in questo progetto, solo folding di eventi
  `NetEvent`, quindi introdotto ora seguendo quel precedente esterno) costruito su
  `gpui_component::progress::Progress` per il riempimento animato, con fasce colore e marker (peak-hold,
  soglia VAD) come overlay `div()` assoluti sopra — non esiste alcun widget "meter" dedicato in
  `gpui-component` da riusare direttamente. Una sola istanza per finestra (`Entity::clone` riusato due
  volte nella pagina "Voice" delle Impostazioni: vicino alla soglia VAD nel gruppo "Transmission" e di
  nuovo nel gruppo "Loopback test", un solo poll loop condiviso), più una seconda istanza indipendente
  nella schermata Test di `ui::audio_wizard` (finestra separata, chiude la nota aperta lasciata lì
  esplicitamente dall'agente del wizard). Test: 11 nuovi in `audio::meter` (`peak_amplitude` su
  silenzio/full-scale/segno/clamp, `LevelStats` round-trip mic/VAD, `None` che azzera il flag invece di
  lasciare un valore leggibile), 9 in `ui::vu_meter` (`mic_band`/`vad_band` pure, `PeakHold` con tempo
  iniettato — nuovo peak che riparte, decadimento monotono, mai sotto il livello live) — 315 totali (da
  295), clippy pulito (solo il warning preesistente su `CodeBlock`). Non testato (stesso esonero di ogni
  altro `Render`/widget `gpui` in questo progetto): il rendering vero e proprio di `VuMeter`, il loop di
  polling stesso.
- **Fix di follow-up al bullet precedente**: aggiunta al wizard (schermata Test, `ui::audio_wizard::
  render_test`) la regolazione del transmit mode/soglia VAD che mancava — segnalato dall'utente confrontando
  con la pagina "Trigger" dell'`AudioWizard` originale (slider soglia + barra colorata dal vivo,
  `AudioWizard.cpp`), assente nel wizard di `rumble` nonostante fosse già raggiungibile dalla pagina "Voice"
  delle Impostazioni vere (`ui::settings::transmit_mode_field`/`vad_threshold_field`) solo *dopo* aver
  chiuso il wizard. Stessa identica `Settings::voice_options` (mai uno stato locale parallelo): nuovo
  dropdown "Mode" (`render_transmit_mode_field`, tre opzioni identiche a `TRANSMIT_MODE_OPTIONS` di
  `ui::settings.rs` — duplicate qui perché quella costante è privata a quel modulo, non importabile) più un
  campo numerico "Voice activation threshold", mostrato solo in modalità "Voice activation" (a differenza
  del precedente "always show" di `ui::settings.rs`: un wizard di primo avvio parte in Push-to-talk, uno
  slider irrilevante prima ancora di scegliere VAD avrebbe letto come rumore, non guida). Il campo numerico
  è costruito a mano (`InputState`/`NumberInput` di `gpui_component::input`, sottoscrizione a
  `InputEvent::Change` che valida/clampa/persiste) seguendo esattamente la tecnica vendorizzata di
  `gpui_component::setting::fields::number::NumberField` (sorgente letto direttamente) — questo modulo non
  usa il framework `SettingField`/`SettingItem`, mai usato da `ui::audio_wizard` per scelta esplicita fin
  dal primo bullet di questo STEP. `update_voice_options` duplicata (privata anche in `ui::settings.rs`,
  stesse identiche chiamate `SettingsStore`/`NetworkBridge::set_voice_options` — un solo setting reale, mai
  una copia parallela). Cambio di firma locale a `dropdown_field` (ora passa anche `&mut Window` a
  `on_select`, i tre call site della schermata Devices aggiornati con un `_window` inutilizzato): serve al
  dropdown "Mode" per riallineare subito il testo mostrato dal campo soglia quando si entra in modalità
  Voice (la soglia risultante è deterministica — sempre 0.5 se si arriva da Ptt/Continuous, dato che
  `TransmitMode` non ha uno slot soglia fuori dalla variante `Voice` — ma il widget potrebbe mostrare ancora
  un valore digitato in una sessione precedente). Nessuna plumbing nuova verso `ui::vu_meter::VuMeter`: la
  sua barra VAD legge già dal vivo `Settings::voice_options.transmit_mode` dallo stesso global
  `SettingsStore` (verificato leggendo il sorgente del widget, non assunto), quindi il marker di soglia
  segue il nuovo campo gratis. Test: 8 nuovi in `ui::audio_wizard` (funzioni pure `transmit_mode_key`/
  `transmit_mode_from_key`/`clamp_vad_threshold`/`transmit_mode_options`, estratte in funzioni nominate
  apposta per essere testabili — la stessa logica in `ui::settings.rs` resta incorporata in closure e non
  testata lì) — 323 totali (da 315), clippy pulito (solo il warning preesistente su `CodeBlock`). Non
  testato, stesso esonero di sempre: il wiring `InputState`/sottoscrizione vero e proprio. **Nota aperta**:
  l'utente ha chiesto anche un'impostazione "Stereo Capture" nel wizard (con avviso se l'input è mono e
  scatta il fallback a duplicazione canale) — rimandata perché dipende dalla cattura stereo di un altro
  agente ancora in corso in parallelo su `audio::capture`/`audio::dsp`/`net::voice`/`state::settings`
  (fuori scope per questo fix, che tocca solo `ui::audio_wizard.rs` per evitare collisioni).

### STEP 7.5 — Cattura audio stereo
Mumble originale invia sempre mono (`opus_encoder_create(SAMPLE_RATE, 1, ...)` hardcoded in ogni call
site, `mumble/src/mumble/AudioInput.cpp`, sola lettura), ma il protocollo non porta alcun campo canali —
il conteggio è implicito nel bitstream Opus (`MumbleUDP.proto`'s `Audio`, `docs/dev/network-protocol/
voice_data.md`). Su richiesta esplicita dell'utente: selezione Mono/Stereo in cattura, con duplicazione
del canale se il device ha un solo canale (più avviso in UI, mai un rifiuto silenzioso), NS/AGC/AEC
eseguiti **indipendentemente per canale** in Stereo (mai bypassati, anche col costo CPU raddoppiato su
quel percorso). **Scope**: solo cattura -> DSP -> encode -> send; ricezione/decode/mix restano mono
(limite noto e accettato di `librumble`, `voice.rs`'s `Decoder::new(1, ..)` hardcoded per ogni sender —
sola lettura, non toccato).

- **`audio::capture`**: nuovo `CaptureChannels` (Mono/Stereo, `Serialize`/`Deserialize`, default Mono).
  `ring_samples_for_frame` (funzione pura, testata) converte un frame nativo del device (N canali
  interleaved) nel/nei campione/i effettivamente spinti nell'anello: Mono invariato (media di tutti i
  canali device, comportamento pre-STEP); Stereo con device >=2 canali prende i primi due canali come
  L/R; Stereo con device a 1 canale duplica quell'unico canale in L=R. `build_input_stream_on` ora
  prende anche `CaptureChannels` e ritorna un `CaptureStreamInfo { channels, duplicated_from_mono }` —
  la capacità dell'anello (`CAPTURE_RING_MS`-derivata) scala per `channels`. `CaptureDrain` guadagna un
  campo `channels` (`new(channels: usize)`, non più `Default`) — `FRAME_SAMPLES` resta un conteggio
  *per-canale* (time-based) invariato, ma un "frame" ora è `FRAME_SAMPLES * channels` `i16` grezzi
  interleaved (sia in `next_frame` sia in `flush_padded`).
- **`audio::dsp::MultiChannelDsp`** (nuovo): uno o due `DspStage` indipendenti (mai un unico
  `AudioProcessing` multi-canale — decisione esplicita dell'utente). `channels == 1` salta del tutto il
  giro de-interleave/re-interleave (stesso comportamento byte-per-byte di ogni STEP precedente a questo).
  `process_render`/`set_delay_ms` inoltrano lo stesso riferimento mono far-end a *entrambi* gli stage
  (la stessa eco fisica di stanza colpisce entrambi i canali mic identicamente) — `DspStage::
  process_render` chiamato due volte, economico (nessuna I/O). Testato: preservazione lunghezza
  frame stereo, nessun panic a scala piena, e — la prova che conta — canale sinistro con rumore
  stazionario e destro in silenzio vero: il destro resta esattamente silenzioso (nessun cross-talk) e
  il sinistro converge come nel caso mono già testato, provando stage realmente indipendenti.
- **`net::voice::VoicePath`**: nuovo parametro `capture_channels: usize` a `start` (letto una volta da
  `audio::VoiceEndpoints::capture_channels`, nuovo campo — mai da `VoiceOptions`, è un fatto di
  stream/device, non una manopola per-connessione). `Encoder::new(channels as u8, ..)` invece di `1`
  hardcoded; `dsp: MultiChannelDsp`; `capture_drain: CaptureDrain::new(channels)`. **Decisione
  sull'accounting**: `packet_samples`/`FRAME_SAMPLES` restano conteggi per-canale (time-based), *non*
  serve alcun parametro canali sparso per il codice di pacchettizzazione di STEP 7.3 — l'unico punto che
  cambia davvero è dove un buffer diventa "quanti `i16` grezzi interleaved", cioè `* self.channels` in
  due punti di `drain_capture` (soglia/slice di `packet_acc`, resize del terminatore). La VAD (mono-only,
  `audio::vad::Vad`, non toccata) fa un downmix del frame interleaved prima dell'analisi quando
  `channels == 2` (nuovo `audio::convert::downmix_interleaved_to_mono`, condiviso con `audio::loopback`
  sotto). **Non hot-appliable**: `capture_channels` non è mai in `VoiceOptions`, quindi
  `update_options` non lo tocca per costruzione (stesso precedente "solo alla prossima connessione" di
  `quality_preset`/jitter margin, ma qui ancora più diretto: cambiare canali di cattura richiede comunque
  riaprire lo stream `cpal`, non solo la connessione).
- **`audio::loopback::LoopbackController`**: condivide lo stesso anello di cattura fisico di
  `VoicePath` — se non fosse stato reso channel-aware, una cattura Stereo avrebbe corrotto silenziosamente
  l'echo test (metà di ogni coppia L/R letta come campione mono indipendente). Ora prende sia
  `capture_channels` sia `playback_channels` (rinominato dal precedente `channels`, che era in realtà
  solo quello di playback), usa `MultiChannelDsp`/`CaptureDrain` come `VoicePath`, e fa il downmix a mono
  **prima** di entrare in `jitter`/`mixer` (che restano mono-only per design, fuori scope qui).
- **Impostazioni**: `Settings::capture_channels: CaptureChannels` (default Mono), nuovo setter
  dedicato `set_capture_channels` — categoria "device/stream-level" come `input_device`/
  `output_device`/`audio_backend`, non dentro `voice_options`. `AudioController` guadagna
  `capture_channels`/`capture_duplicated_from_mono` (campi semplici, **non** un atomico dietro `Arc` come
  `audio::meter::LevelStats`: a differenza di un livello VU pubblicato dal thread di rete e letto dal
  thread gpui, questo fatto è determinato una sola volta, sincronamente, sullo stesso thread gpui che
  già possiede l'intero `AudioController` — nessun confine di thread da proteggere, quindi nessun bisogno
  dell'atomico) più `set_capture_channels(...)` (riapre solo lo stream input, stesso pattern di
  `set_input_device`). UI: nuovo dropdown "Capture channels" nel gruppo "Devices" della pagina "Audio
  Devices" (`ui::settings`), applicato subito; banner di avviso (`cx.theme().warning`, mostrato solo
  quando `capture_duplicated_from_mono()` è vero) sotto al dropdown. **Non toccato**: il "Stereo Capture"
  nel wizard di primo avvio (`ui::audio_wizard`, nota aperta lasciata lì da un altro agente in parallelo
  in attesa proprio di questo STEP) — l'API di cui aveva bisogno (`Settings::capture_channels`,
  `AudioController::set_capture_channels`) ora esiste, ma cablarla nella UI del wizard resta fuori scope
  qui (il brief di questo STEP indicava solo `ui::settings`) ed è stato lasciato deliberatamente intatto
  per non collidere con quel lavoro in corso.
- **Correzione reale trovata scrivendo i test, non solo assunta dal brief**: il brief (basato sulla
  lettura di `audiopus-0.2.0`) affermava che un decoder Opus mono rifiuta con un errore pulito un payload
  realmente a 2 canali. `librumble` dipende in realtà dal crate `opus` (non `audiopus`, vedi
  `codec.rs`'s module doc), e verificato dal vivo in questo ambiente: decodificare un payload
  genuinamente stereo con un `Decoder::new(1, ..)` **non produce un errore** — ritorna `Ok` con campioni
  plausibili ma silenziosamente sbagliati. Il limite noto/accettato lato ricezione (fuori scope,
  `librumble` sola lettura) è quindi **misdecodifica silenziosa, non un rifiuto pulito** — corretto qui
  dopo verifica diretta, non lasciato come assunzione del brief. Il test che tentava di dimostrarlo
  tramite quell'errore è stato sostituito con uno che verifica il round-trip invio reale su UDP (nessun
  errore/panic con un buffer davvero stereo) più un test diretto che `Encoder::new(2, ..)` — esattamente
  i valori che `VoicePath::start` calcola — produce `.channels() == 2`.
- **Nota di processo**: durante questo STEP, `ui::audio_wizard.rs` è stato osservato transitoriamente non
  compilare (modifiche non mie, di un altro agente in esecuzione in parallelo sullo stesso repository,
  poi risolte e committate autonomamente come `1709f15`) — non toccato da questo STEP, nessuna riga di
  quel file fa parte del diff qui descritto.
- Test: 20 nuovi (4 in `audio::convert` per `downmix_interleaved_to_mono`; 5 in `audio::capture` per
  `ring_samples_for_frame`/`CaptureDrain` stereo; 5 in `audio::dsp` per `MultiChannelDsp`; 5 in
  `net::voice` per pacchettizzazione stereo, `update_options` che non tocca i canali, encoder a 2 canali,
  round-trip UDP stereo; 1 in `audio::loopback` per il downmix prima del mixer mono) — 343 totali (335
  se si esclude il lavoro non mio già presente/committato in parallelo durante questo STEP, cioè 315 +
  20), clippy pulito (solo il warning preesistente su `CodeBlock`). Non testato, stesso esonero di
  sempre: comportamento reale del device `cpal` (nessun device audio nel devcontainer), il vero
  callback di cattura oltre alla sua logica pura già isolata in `ring_samples_for_frame`.

### STEP 7.6 — Voice activation fixes

Quattro bug reali segnalati dall'utente su test dal vivo della VAD, sia nella finestra Settings
(`ui::settings`) sia nel wizard di setup audio (`ui::audio_wizard`) — tutti e quattro indagati leggendo
il sorgente vendorizzato prima di scrivere codice (radice confermata, non ipotizzata), e affrontati
insieme perché il primo cambia la forma dati che gli altri tre finiscono per toccare comunque.

- **Bug 1 (il più profondo): la soglia VAD in Settings risultava "non modificabile"**. Causa reale:
  `net::voice::TransmitMode::Voice(f32)` portava la soglia come payload della propria variante — l'unico
  posto in cui viveva. Il setter di `ui::settings::vad_threshold_field` scriveva la soglia solo dentro un
  `if let TransmitMode::Voice(_) = o.transmit_mode { .. }`: un no-op silenzioso ogni volta che la
  modalità corrente non era già `Voice` — e `Ptt` è il default dell'app (`VoiceOptions::default()`), quindi
  un utente che provava a impostare la soglia prima di essere mai passato a Voice activation vedeva ogni
  modifica scartata senza errore, senza feedback: esattamente "non modificabile". **Fix**: `TransmitMode`
  diventa un enum a 3 varianti senza payload (`Ptt`/`Voice`/`Continuous`, ora anche `Eq`); `VoiceOptions`
  guadagna un campo indipendente `vad_threshold: f32` (default 0.5, identico al vecchio fallback),
  sempre presente e sempre modificabile a prescindere dalla modalità corrente. Toccati tutti i punti che
  facevano match su `TransmitMode::Voice(threshold)`: `VoicePath::should_transmit`/`start`/
  `update_options` (ora leggono `options.vad_threshold`, con un nuovo campo `VoicePath::vad_threshold`
  tenuto allineato per il trace diagnostico), `ui::settings::transmit_mode_field` (il dropdown modalità
  perde tutta la danza "preserva la soglia precedente" — con un campo indipendente non serve più),
  `ui::settings::vad_threshold_field` (ora legge/scrive incondizionatamente, nessun guard di modalità),
  `ui::audio_wizard` (stesso fix, più `render_transmit_mode_field`/`transmit_mode_from_key` semplificati:
  non c'è più nulla di mode-specifico da preservare in un giro Ptt→Voice), `ui::vu_meter` (la lettura del
  marker soglia ora è `voice_options.vad_threshold`, non più il payload della variante). **Shape di
  serializzazione, dichiarato onestamente come richiesto**: un `settings.toml` pre-STEP-7.6 con la vecchia
  forma `Voice(f32)` non deserializza più (variante unit vs. variante con payload sono forme TOML
  incompatibili) — l'intero file fallisce il parse e l'intero `Settings` ricade su `Settings::default()`,
  stesso degrado già accettato per la migrazione `ptt_key: String → KeyCombo` di STEP 7.2.
- **Bug 2: i pulsanti +/- dei campi `SettingField::number_input` non toccavano mai il valore reale**.
  Confermato leggendo `InputState::on_number_input_step`/`step_value` nel sorgente vendorizzato di
  `gpui_component` (non assunto): il default di `InputState` è `number_step: Some(NumberStep::Fixed(1.0))`
  con `number_min`/`number_max` assenti; quando `number_step` è `Some` (sempre, in questo caso),
  `on_number_input_step` calcola il nuovo valore *internamente* e lo applica via
  `replace_text_in_range_silent` — che cambia solo il testo visualizzato e **non emette mai**
  `NumberInputEvent::Step`, l'evento a cui la sottoscrizione reale di `NumberField` (vendorizzata) è
  agganciata per applicare `NumberFieldOptions`'s min/max/step veri e persistere il valore. Dato che
  `NumberField::render` costruisce il proprio `InputState` senza mai chiamare `.step()/.min()/.max()`, il
  default vince sempre: ogni campo `SettingField::number_input` di questo progetto (soglia VAD, margine
  jitter buffer, guadagno massimo AGC, bitrate/durata frame custom, le due impostazioni di loopback)
  aveva pulsanti +/- che cambiavano il numero mostrato ma non toccavano mai `VoiceOptions`/
  `LoopbackOptions` reali. **Non è patchabile nella dipendenza** — fix lato `rumble`: nuovo helper
  `ui::settings::number_field` che costruisce a mano `InputState`/`NumberInput` con `.step()/.min()/
  .max()` impostati correttamente (verificato che `step_value` clampa davvero contro `number_min`/
  `number_max` quando presenti, e che `replace_text_in_range_silent`'s "silent" sopprime solo l'UI di
  completamento — mai l'emissione di `InputEvent::Change`, verificato leggendo `replace_text_in_range`
  riga per riga) — un'unica sottoscrizione `Change` cattura sia le modifiche digitate sia quelle da
  pulsante. Stessa tecnica di `NumberField::render` vendorizzato (`window.use_keyed_state`, per non perdere
  focus/cursore a ogni render), mirror e correzione di quanto `ui::audio_wizard` aveva già costruito a
  metà per la propria soglia VAD (mancavano solo `.step(0.05).min(0.0).max(1.0)`, aggiunti lì). Tutti e
  sette i campi numerici di `ui::settings` migrati; nessun test nuovo per il widget in sé (stesso esonero
  "rendering `gpui` non testabile" di sempre) — la vera correzione era di configurazione, non di logica
  pura.
- **Bug 3: il VU-meter era incorporato due volte nella pagina "Voice" di Settings**, senza motivo — stessa
  `Entity<VuMeter>` (`Entity::clone`, un solo poll loop condiviso) renderizzata sia nel gruppo
  "Transmission" (vicino alla soglia VAD) sia in `loopback_test_group`. Rimossa dal gruppo Loopback,
  tenuta solo vicino alla soglia — è lì che il marker VAD del meter ha senso.
- **Bug 4: il VU-meter del wizard non mostrava mai VAD dal vivo**, perché `audio::loopback::
  LoopbackController` chiamava sempre `level_stats.set_vad(None)` (per design dichiarato nel proprio STEP
  7.2: "il loopback non ha alcun concetto di VAD"). Ma la schermata Test del wizard non ha alcuna
  `net::voice::VoicePath` reale (nessuna connessione server esiste al primo avvio) — l'unico percorso
  audio vivo lì è proprio `LoopbackController`, quindi con VAD fissato a `None` lo slider soglia appena
  corretto (Bug 1) non poteva mai avere un riscontro visivo dal vivo mentre lo si regolava. **Fix**:
  `LoopbackController` ora costruisce/esegue un proprio `audio::vad::Vad` (stesso downmix mono-prima-
  dell'analisi di `VoicePath::should_transmit` per la cattura stereo) e pubblica la probabilità reale via
  `level_stats.set_vad(Some(probability))`, ma solo quando la modalità di trasmissione configurata è
  `Voice` — esplicitamente `None` altrimenti, stessa regola "significativo solo sotto Voice mode" che
  `VoicePath` già segue. **Confine architetturale rispettato**: `audio::loopback` resta deliberatamente
  senza alcuna dipendenza da `net::` (dichiarato nel proprio doc di modulo) — non riceve `net::voice::
  VoiceOptions`/`TransmitMode` direttamente, ma un nuovo tipo `audio::loopback::LoopbackDspOptions`
  (aec/ns/agc + un `voice_activation_enabled: bool`, non la soglia — mai letta da `LoopbackController`,
  che non ha alcuna decisione di trasmissione da prendere, solo un livello da pubblicare); `net::bridge`
  è l'unico punto che traduce da `VoiceOptions` (già lì per altri motivi) al nuovo tipo, ai due call site
  già esistenti (`LoopbackController::new`/`update_dsp`, quest'ultimo rinominato solo nella firma dei
  parametri, non nel nome). Effetto collaterale positivo: la firma di `LoopbackController::new` passa da
  7 parametri scalari a 4 (evitando anche un potenziale nuovo warning clippy `too_many_arguments`).
- Test: 1 nuovo in `net::voice` (`vad_threshold` sopravvive a `update_options` a prescindere dalla
  modalità corrente — prova diretta del fix del Bug 1), 4 nuovi in `audio::loopback` (VAD pubblicata solo
  con voice activation attiva, esplicitamente assente altrimenti, hot-apply via `update_dsp`, downmix
  stereo prima dell'analisi VAD — mirror dello stile di test già usato in `net::voice` per la stessa
  logica), 2 test rimossi e 1 aggiunto in `ui::audio_wizard` (la logica "il payload di Voice viene
  ignorato"/"la soglia precedente sopravvive al giro" non esiste più, non essendoci più un payload da
  preservare — sostituiti da un singolo round-trip su tutte e tre le opzioni) — 347 totali (da 343),
  clippy pulito (solo il warning preesistente su `CodeBlock`). Non testato, stesso esonero di sempre: il
  widget `number_field`/`NumberInput` vero e proprio (nessun `TestAppContext` di click-simulation esiste
  in questo progetto, costruirne uno sarebbe sproporzionato per questo fix — stesso precedente già
  accettato per ogni altro widget `gpui` del progetto).

#### STEP 7.6 hotfix — due bug reali trovati testando dal vivo il binario, non nel devcontainer sandboxato

**Lezione di processo**: nessuno dei due bug seguenti era rilevabile da `cargo build`/`test`/`clippy` — solo
eseguendo davvero il binario sull'hardware reale dell'utente. D'ora in poi ogni cambiamento UI/rendering va
verificato con un run reale prima di dichiararlo completo, non solo con la suite automatica.

- **Crash all'avvio, non ancora completamente diagnosticato**: `RefCell already mutably borrowed` dentro
  `gpui_linux`'s Wayland backend (`is_subpixel_rendering_supported`'s `client.borrow()`, non `set_app_id`
  come inizialmente mal letto — riga esatta riverificata sul sorgente vendorizzato pinnato). Non
  riproducibile nel devcontainer sandboxato nemmeno dopo diversi tentativi (avvio pulito, wizard forzato,
  run fino a 30s) — probabile race legata a timing/compositor reale (precedente noto lato zed upstream:
  PR #35331 ha dovuto fare revert di wlr-layer-shell per un identico crash di reentrancy). Ipotesi più
  concreta: un `settings.toml` reale scritto da una build pre-STEP-7.6 non deserializza più con la nuova
  forma di `TransmitMode::Voice` (vedi sotto), il che azzera silenziosamente `audio_wizard_shown` e
  riattiva il wizard forzato al primo avvio — la stessa classe di "apertura di una seconda finestra durante
  lo startup" del precedente upstream. **Mitigato indirettamente** dal fix di deserializzazione qui sotto
  (che impedisce quella specifica ri-attivazione spuria del wizard), ma non confermato come causa
  completa — resta da verificare dal vivo.
- **`TransmitMode`/`VoiceOptions` deserializzazione retrocompatibile**: la Bug 1 fix sopra dichiarava
  onestamente che un `settings.toml` pre-STEP-7.6 sarebbe degradato a `Settings::default()` — accettabile
  in isolamento, ma un effetto collaterale non previsto allora: perdere `audio_wizard_shown` insieme al
  resto silenziosamente ri-arma il wizard forzato di `main.rs` a ogni avvio successivo (vedi sopra).
  **Fix**: `Deserialize` per `TransmitMode` ora scritto a mano invece che derivato — accetta sia la forma
  corrente (stringa nuda) sia la vecchia forma newtype-variant (`{ Voice = <soglia> }`), scartando la
  soglia legacy (che ricade sul default del nuovo campo indipendente) ma senza far fallire l'intero
  `VoiceOptions`. `VoiceOptions::vad_threshold` guadagna anche `#[serde(default = "default_vad_threshold")]`
  — necessario a parte, dato che quel campo non esiste affatto (non solo con forma diversa) in un file
  scritto prima che esistesse. 3 nuovi test in `net::voice` (forma legacy, forma corrente, l'intero
  `VoiceOptions` sopravvive con ogni altro campo intatto) — 350 totali, clippy pulito.
- **Campi numerici di `ui::settings` vuoti al primo render sotto lo scroll**: `number_field` (Bug 2 fix
  sopra) costruiva l'`InputState` con `.default_value(...)`, la cui applicazione del testo è *deferita*
  (`state.rs` vendorizzato: "sarà impostato durante `prepare_if_need` in `element.rs`") — innocuo per un
  campo già visibile nel primo frame (qualcos'altro, es. il poll del VU-meter, causa comunque un repaint di
  follow-up che applica l'update pendente), ma ogni campo costruito da `window.use_keyed_state` più in
  basso nella pagina scrollabile viene creato solo alla prima volta che entra nel viewport — senza garanzia
  di un secondo repaint che completi l'update deferito. Testato dal vivo: casella vuota, permanente, nessun
  cursore. **Fix**: `set_value(...)` esplicito subito dopo la costruzione al posto di `.default_value(...)`
  — stesso percorso immediato (`replace_text`) già usato e verificato dal blocco "sync se cambiato
  dall'esterno" della stessa funzione.

#### /simplify pass sull'intera giornata (dc48b06..HEAD + working tree)

4 agenti paralleli (reuse/semplificazione/efficienza/altitude) sull'intero diff di oggi. Convergenza forte
su un tema: `ui::audio_wizard` duplicava diverse funzioni di `ui::settings` invece di importarle (stesso
precedente `pub(crate)` già usato per `device_setting_value`/`device_setting_from_value`/
`dropdown_options_with_default_label`, non esteso al resto). Applicato:
- `update_voice_options`, `TRANSMIT_MODE_OPTIONS`/`transmit_mode_options`/`transmit_mode_key`/
  `transmit_mode_from_key`/`clamp_vad_threshold` promossi `pub(crate)` in `ui::settings`, copie locali in
  `ui::audio_wizard` eliminate (~120 righe nette rimosse lì); i relativi test spostati in `ui::settings::
  tests`, dove le funzioni vivono ora davvero.
- Nuovo `ui::settings::build_number_input_state` (`pub(crate)`) — estrae il fix di materializzazione
  eager (`set_value` invece di `.default_value(...)`, vedi hotfix sopra) in un helper condiviso, usato sia
  da `number_field` sia dal campo soglia VAD del wizard, che aveva lo stesso bug latente (non ancora
  osservato lì solo perché il poll loop del VU-meter forza sempre un repaint di follow-up nelle vicinanze).
- **Altitude, il fix più importante**: `state::SettingsStore::had_existing_config` usava
  `existing.is_some()` (successo del parse), non l'esistenza del file — la vera causa ricorrente dietro
  l'hotfix di deserializzazione sopra: *qualsiasi* futuro cambio di forma di *qualsiasi* campo avrebbe
  potuto azzerare l'intero `Settings` e riarmare silenziosamente il wizard forzato. Ora `file_existed` è
  letto da `path.exists()`, indipendente dal parse — un test preesistente (`had_existing_config_is_false_
  for_a_corrupt_file`) è stato invertito di proposito, non è una regressione.
- `audio::loopback::LoopbackController::tick`: rimossa un'allocazione `Vec::new()` per tick (ogni 20ms)
  riusando un nuovo campo `frame_scratch` (stesso precedente di `downmix_scratch`/`vad_mono_scratch`); la
  consegna dei frame `pending` non alloca più due `Vec` per tick (`mem::take`+`partition` → rimozione in
  place via `swap_remove`, sicuro perché `JitterBuffer` è già indicizzato per `frame_number`, non per
  ordine di chiamata).
- `AudioController::{open, set_input_device, set_capture_channels, set_output_device, set_backend}`:
  estratto `resolve_input`/`resolve_output`, eliminando 6 copie del blocco "device con nome, o default
  dell'host".
- Rimosso `AudioController::host_name()` (STEP 7.4, `#[allow(dead_code)]`) — a differenza di `input_device_
  name`/`output_device_name` (preesistenti, fuori scope), non era mai referenziato nemmeno da un test.

**Skippato deliberatamente** (costo/beneficio sproporzionato o fuori scope): il vincolo "1 o 2 canali"
ri-clampato in 3 punti (`capture.rs`/`voice.rs`/`dsp.rs`) — risolverlo per davvero richiederebbe
propagare `CaptureChannels` al posto di `usize` ovunque, toccando decine di call site di test per
rimuovere 3 righe di clamp difensivo; la doppia enumerazione `cpal::available_hosts()` in `resolve_host`/
`available_host_names` — è una lista statica compilata, non una vera query costosa, il costo reale è
altrove (l'enumerazione dispositivi, non toccata); il caching delle liste dispositivi nella pagina
Settings/Wizard (ri-enumerate a ogni render) — richiederebbe nuovo stato di finestra per un guadagno reale
ma su una pagina aperta raramente; `ui::vu_meter`'s `format!()` per tick (20ms) — costo trascurabile per
una stringa di 1-3 caratteri; il boilerplate di error-handling dei dispositivi (`ui::settings` vs
`ui::audio_wizard::apply_device_result`) — condividerlo richiederebbe genericizzare su due tipi `Entity`
diversi, sproporzionato per ~10 righe.

350 test totali (invariato, solo test spostati/invertiti), clippy pulito.

### STEP 7.7 — Chiave privata dell'identità nel Keychain di sistema — inserito via `/grill-me`
Step intermedio non pianificato in origine, aperto su richiesta esplicita dell'utente prima di STEP 8:
oggi ogni identità è un file `.p12` (certificato + chiave privata) con password vuota sotto la directory
dati per-utente (`identity::store::IdentityStore`, STEP 3) — la confidenzialità della chiave riposa
interamente sui permessi filesystem. Decisioni prese in sessione di grilling dedicata (non ancora
implementate, da fare in questo STEP):

- **Scope**: solo la **chiave privata** si sposta nel Keychain di sistema — il certificato X.509 non è
  materiale sensibile (viene comunque presentato in chiaro a ogni server nel TLS handshake) e resta,
  insieme a label/timestamp, in un piccolo indice di metadati su filesystem. Questo tiene il blob
  spostato nel Keychain piccolo (poche centinaia di byte per chiavi ECDSA P-256 generate da `rumble`,
  comunque sotto al limite Windows anche per chiavi RSA importate dal backup del client originale) senza
  dover incapsulare l'intero PKCS#12.
- **Libreria**: [`keyring`](https://crates.io/crates/keyring), pin esatto **v4.x** (architettura recente
  `keyring-core` + crate di backend separati per piattaforma — macOS Keychain, Windows Credential
  Manager, Secret Service via D-Bus su Linux). Rischio noto e accettato consapevolmente: la v4 è una
  rifattorizzazione recente (rilasci settimanali, almeno una versione già ritirata/yanked nell'ultimo
  mese) — l'alternativa più matura era la v3.x monolitica (singolo crate, feature flag, maggioranza
  dell'ecosistema), scartata su scelta esplicita dell'utente nonostante la raccomandazione contraria in
  sessione di grilling.
- **Fallback senza Keychain**: se il backend nativo non è raggiungibile a runtime (nessun demone
  Secret Service su Linux — incluso potenzialmente questo stesso devcontainer headless usato per
  build/test — o comunque un errore del backend), la chiave privata torna silenziosamente al vecchio
  storage su file, con un log esplicito. L'app resta sempre utilizzabile.
- **Migrazione**: ogni `.p12` legacy trovato su disco viene migrato in automatico e in modo sicuro al
  primo accesso (`IdentityStore::list()`/`load()`) — legge il file, sposta la chiave nel Keychain,
  riscrive i metadati nel nuovo formato, e cancella il vecchio `.p12` solo dopo aver verificato che la
  voce Keychain sia rileggibile. Stesso meccanismo bulk riusato quando l'utente flippa il toggle sotto.
- **UI**: nuovo toggle esplicito "Usa Keychain di sistema" nella pagina Identità delle Impostazioni,
  **off di default** (opt-in — nessuna migrazione di massa non richiesta al primo avvio dopo l'update;
  chi non tocca il toggle vede comportamento invariato). Attivarlo/disattivarlo con identità già esistenti
  innesca subito la migrazione bulk (stesso meccanismo write-verify-poi-cancella di cui sopra) — lo stato
  reale coincide sempre con la posizione del toggle, mai una divergenza silenziosa.
- **Granularità**: una voce Keychain per identità (coerente col modello 1-file-per-identità attuale;
  non un unico blob con tutte le chiavi) — costo accettato: possibili prompt di sistema ripetuti su
  macOS nel tempo (uno per identità alla prima lettura, non ripetuto dopo un "consenti sempre").
- **Test**: nuovo trait interno (`SecretStore` o simile) con due implementazioni — `keyring` reale in
  produzione, mock in-memory nei test — stesso pattern già in uso per `IdentityStore::at()`/`TestDir`.
  Nessuna perdita di copertura sulla logica di `IdentityStore` (migrazione, indice, list/delete); il
  backend reale resta strutturalmente non testabile in questo ambiente (nessun demone Secret Service
  garantito, niente Windows/macOS), stesso esonero già dichiarato per altro codice hardware-dipendente.
- **Rischi residui accettati, non bloccanti**: perdita di portabilità "copia il file altrove" per le
  identità che scelgono il Keychain (mitigata dal restare opt-in e dal fatto che import/export da file
  restano comunque disponibili); dipendenza da un'API ancora giovane (v4.x) — mitigata dal pin esatto,
  stessa filosofia già in uso per `gpui`/`gpui-component` (STEP 1/5.9).

**Correzione, seconda sessione di grilling nello stesso STEP**: identificato un problema indipendente
dal Keychain — l'identificatore `directories::ProjectDirs` usato da `identity::store`/`state::settings`
era `("info.mumble", "rumble", "rumble")`, un dominio (`mumble.info`) che non appartiene al proprietario
di questo progetto (appropriazione indebita, non solo una scelta stilistica: su macOS diventa
letteralmente il bundle identifier `info.mumble.rumble.rumble` — verificato leggendo il sorgente
vendorizzato di `directories`, che unisce `qualifier.organization.application` senza deduplicare;
Windows usa solo `organization\application`, ignorando il qualifier; Linux ignora sia qualifier che
organization, usa solo `application`). Sostituito con `("me", "nico9889", "rumble")` (dominio
`nico9889.me`, di proprietà dell'utente) — split pulito invece di una replica letterale del vecchio
pattern: produce `me.nico9889.rumble` su macOS (nessuna coda doppia) e `nico9889\rumble` su Windows
(ripulito anche il "rumble\rumble" preesistente, non solo il dominio). Centralizzato in una nuova
costante condivisa `app_identity::PROJECT_DIRS_IDENTIFIER` (nuovo modulo `crates/rumble/src/
app_identity.rs`), usata da entrambi i call site esistenti e già pronta per il "service" del Keychain
di questo stesso STEP. **Nessuna migrazione**: build di sviluppo, nessun dato reale sotto il vecchio
identificatore da preservare (deciso esplicitamente dall'utente) — i vecchi dati restano semplicemente
orfani sotto il path risolto dal vecchio identificatore, mai più letti. 350 test invariati (nessuna
logica nuova, solo un cambio di costante), clippy pulito (solo il warning preesistente su `CodeBlock`).

**Implementazione** (stesso STEP, terza sessione): tutte le decisioni sopra sono ora codice.
`identity::secret_store` introduce il trait `SecretStore` (`set_secret`/`get_secret`/`delete_secret`,
`&self`) con due implementazioni — `KeyringSecretStore` (`keyring` v4.1.5 pin esatto, API
`v1`-compatibile: `keyring::Entry::new(service, id)`, `service` = `app_identity::
keychain_service_name()` = `"me.nico9889.rumble"`, stessa costante di STEP 3/7.7's identificatore) e,
solo in test, `MockSecretStore` in-memory (più una variante `poisoned()` per simulare un Keychain
irraggiungibile). `identity::store::IdentityStore` distingue due formati su disco solo tramite
estensione — `.p12` (legacy, cert+chiave insieme) e `.cert` (nuovo: solo certificato, chiave nel
Keychain sotto un `id` = stem del filename, lo stesso già usato come nome del file) — nessun flag
separato da tracciare, il formato di un'identità è il suo file. `save()` scrive `.cert` quando il
flag interno `use_keychain` (un `AtomicBool`, non un campo comune: seedato/aggiornato da `ui::settings`
via `set_use_keychain`/`migrate_all`) è attivo, con fallback silenzioso su `.p12` (log `tracing::warn!`)
se la scrittura sul Keychain fallisce per qualunque motivo. `list()`/`load()` dispatchano solo
sull'estensione, indipendentemente dal flag. `migrate_all(use_keychain: bool)` è l'unico punto
d'ingresso per la migrazione bulk: scandisce la directory, migra ogni identità nel verso richiesto
(write-verify-poi-cancella, sia andata `migrate_to_keychain` che ritorno `migrate_to_file`), salta
(con `tracing::warn!`, non abortisce l'intera scansione) le identità la cui migrazione fallisce, e
riporta `Vec<MigratedIdentity>` (vecchio path + nuovo path) — necessario perché una migrazione
rinomina sempre il file, e `state::settings::Settings::active_identity_path` lo referenzia per path.

**Deviazione minore rispetto al design originale**: la migrazione "al primo accesso (`list()`/
`load()`)" descritta sopra è stata spostata interamente dentro `migrate_all()`, chiamata da
`ui::settings::SettingsWindow::new()` (con il valore persistito del toggle) oltre che al flip del
toggle stesso — non dentro `list()`/`load()` stessi. Motivo: solo `ui::settings` ha accesso a `cx`/
`SettingsStore` per riconciliare `active_identity_path` quando una migrazione rinomina il file
attualmente attivo (`reconcile_active_identity_path`); farlo dentro `IdentityStore::list()` avrebbe
rinominato file silenziosamente senza modo di aggiornare quel riferimento, un bug di correttezza reale
non solo una scelta di stile. L'effetto pratico ("self-healing" a ogni apertura della pagina Identità
quando il toggle è già attivo) resta lo stesso di quanto descritto sopra.

**UI**: nuovo gruppo "Storage" in cima alla pagina Impostazioni → Identità, con un solo switch "Use
system Keychain" — persiste tramite `Settings::use_keychain_for_identities` (nuovo campo, default
`false`) e, nello stesso click, chiama `migrate_all` e riconcilia `active_identity_path`; il toggle
viene persistito solo se `migrate_all` non fallisce a livello di scansione (coerenza "il toggle
riflette sempre lo stato reale" anche in caso di errore).

**Test**: 8 nuovi test in `identity::store::tests` (salvataggio/lettura/cancellazione in modalità
Keychain, fallback su file quando il Keychain è "avvelenato", migrazione bulk in entrambe le direzioni,
no-op quando non c'è nulla da migrare, skip di una migrazione fallita senza toccare l'originale) più 1
in `state::settings::tests` (persistenza del nuovo campo). 358 test totali (350 + 8), tutti verdi;
clippy pulito (stesso unico warning preesistente su `CodeBlock`). Verificato nel devcontainer
(`cargo build`/`test`/`clippy -p rumble --all-targets`).

**Correzione post-implementazione (stesso STEP, quarta sessione)**: due richieste dell'utente dopo aver
rivisto l'implementazione sopra. (1) `migrate_all` non deve fallire "silenziosamente" — se una singola
identità nel bulk falliva, veniva semplicemente saltata (loggata con `tracing::warn!`) mentre le altre
proseguivano, e il toggle in UI veniva comunque persistito come riuscito. (2) **la migrazione dev'essere
atomica e reversibile in caso di fallimento** — non bastava segnalare l'errore, l'intero batch doveva o
riuscire per intero o non toccare nulla.

Implementato con un design a due fasi (`stage` poi `commit`/`rollback`), non più un singolo passaggio
che migra-e-cancella identità per identità:
1. **Stage**: per ogni identità da migrare, scrive e verifica la *nuova* copia (voce Keychain + `.cert`,
   oppure `.p12` combinato) ma non tocca l'originale. Un fallimento qui pulisce solo il proprio residuo
   parziale (es. la voce Keychain appena creata) — l'originale di quella stessa identità, e quello di
   ogni altra identità, resta intatto.
2. **Commit o rollback, sull'intero batch**: se *ogni* identità si è "stage-ata" con successo, cancella
   ogni originale ormai superato e solo a quel punto aggiorna il flag `use_keychain` — la migrazione è
   fatta. Se anche una sola fallisce, annulla ogni stage già completato (cancella la sua copia nuova
   appena scritta) e lascia `use_keychain` invariato — nessun originale è mai stato toccato, quindi non
   c'è nulla da ripristinare su quel lato.

`IdentityStore::migrate_all` ora ritorna `MigrationOutcome { migrated: Vec<MigratedIdentity>, failures:
Vec<IdentityError> }` (prima: `Vec<MigratedIdentity>` nudo) — niente più stato "parzialmente riuscito"
osservabile: o `failures` è vuoto e `migrated` contiene tutto, o `migrated` è vuoto e `failures` spiega
perché. `ui::settings`'s toggle handler ora fa match esplicito su `outcome.all_succeeded()`: in caso di
fallimento non persiste `Settings::use_keychain_for_identities` — dato che lo switch legge il proprio
valore sempre da `SettingsStore` a ogni render, il semplice "non persistere" è già l'"unflip" richiesto
dall'utente, senza bisogno di ripristinare manualmente nulla (il flag interno di `IdentityStore` non è
mai stato toccato in caso di fallimento, per lo stesso motivo). Un nuovo messaggio d'errore
(`migration_failure_message`) mostra quante identità sono coinvolte e il dettaglio del primo errore.

**Test**: 1 test rinominato (`migrate_all_reports_a_failure_instead_of_hiding_it`, stessa asserzione di
prima ma nomi aggiornati ai nuovi campi `MigrationOutcome`) + 1 nuovo
(`migrate_all_rolls_back_every_identity_if_even_one_fails`, due identità nello stesso batch, una sola
forzata a fallire tramite un nuovo `MockSecretStore::failing_for` mirato per id — verifica che *entrambe*
restino intatte come `.p12`, non solo quella fallita). 359 test totali (358 + 1), tutti verdi; clippy
pulito. Verificato nel devcontainer.

### STEP 8 — Server list & preferiti — ✅ fatto
Elenco server salvati (`crate::servers`), finestra singleton "Server List" (`ui::server_list`), dialog
aggiungi/modifica con dropdown identità. No Bonjour/zeroconf, no lista server pubblici, no ping — scope
volutamente ridotto rispetto al `ConnectDialog` originale (che ha anche quello). Design deciso in una
sessione `/grill-me` dedicata, verificando prima il comportamento dell'originale
(`ConnectDialog`/`ConnectDialogEdit`/`Database::{get,set}Favorites` in `mumble/src/mumble/`).

- **Modello dati**: `servers::Favorite { id: String (UUID v4), name, host, port, username, password:
  FavoritePassword, url: Option<String>, identity_path: Option<PathBuf> }`. `id` è stabile alla
  rinomina/modifica (non derivato da nome/host come l'originale) — chiave sia per il Keychain sia per un
  futuro "ultimo preferito connesso". `url` mantenuto per parità con l'originale (`FavoriteServer::qsUrl`)
  anche se in questo STEP viene popolato solo dal parsing di un link incollato, mai da un campo form
  dedicato. `identity_path` è un'aggiunta rumble-only: l'originale non ha un concetto di identità per
  singolo server (la sceglie globalmente).
- **Password**: `FavoritePassword { None, Plaintext(String), Keychain }` — stesso trucco "il formato è
  marcato sul dato stesso" di `identity::store`'s estensione `.p12`/`.cert`, qui come campo invece che
  come estensione di file (un preferito non ha un file proprio). Dietro un proprio toggle
  (`Settings::use_keychain_for_servers`), indipendente da `use_keychain_for_identities` — un preferito
  può avere la password nel Keychain mentre le identità restano su file, o viceversa. Deviazione
  esplicita dall'originale, che salva sempre in chiaro in SQLite.
- **Migrazione generalizzata**: la logica atomica stage/commit-or-rollback di STEP 7.7
  (`identity::IdentityStore::migrate_all`) è stata promossa a un driver generico condiviso
  (`crate::migration::run`, `MigrationOutcome<T, E>`), usato sia da `IdentityStore::migrate_all` (nessun
  cambiamento di comportamento osservabile, verificato dagli stessi 26 test) sia da
  `servers::FavoritesStore::migrate_all` — stesso principio "o migra tutto il batch, o niente" applicato
  alle password dei preferiti. `crate::secret_store` (già di STEP 7.7) è stato promosso allo stesso modo
  da modulo privato di `identity::` a modulo di primo livello, condiviso dai due store.
- **Storage della lista**: `Vec<Favorite>` è un campo di `state::Settings` (stesso file TOML, stesso
  pattern save-on-change di ogni altro campo) — non un file/store dedicato come `IdentityStore`, perché un
  preferito è un piccolo record strutturato, non materiale crittografico grezzo. `FavoritesStore`
  (`crate::servers`) possiede solo il backend Keychain + il toggle corrente, mai la lista stessa; i suoi
  metodi (`save`/`remove`/`resolve_password`/`migrate_all`) prendono e restituiscono `Favorite` semplici,
  lasciando al chiamante (`ui::server_list`) leggere/scrivere `SettingsStore`.
- **UI**: nuova finestra singleton "Server List" (`ui::server_list`, stesso pattern `WindowHandle<Root>`-
  in-un-`Global` di `ui::settings`), aperta dalla nuova voce di menu top-level "Server" > "Connect..."
  (mirror della posizione del menu `menuServer` dell'originale, prima di "Settings"). Lista ordinata
  alfabeticamente per nome (solo in visualizzazione, nessun ordine persistito), righe con
  Connect/Edit/Remove (Remove con dialog di conferma, `window.open_alert_dialog`). Dialog aggiungi/modifica
  (`FavoriteForm`, entità `Render` a sé come `KeystrokeCapture`/`VuMeter` — non una chiusura semplice,
  serve stato proprio per i campi e il picker identità) con controllo automatico degli appunti per un link
  `mumble://` all'apertura (mirror di `ConnectDialogEdit::updateFromClipboard`, notice con pulsanti
  Fill/Discard) — parser dedicato `servers::parse_mumble_url` (niente dipendenza `url`, già disponibile
  `percent-encoding`). Picker identità come lista di bottoni selezionabili (nessun widget dropdown
  standalone esisteva già fuori dal framework `gpui_component::setting`), non un vero menu a tendina.
  La finestra si chiude da sola alla connessione riuscita (`ui::server_list::close_if_open`, chiamato da
  `main.rs` su `NetEvent::ServerConnected`) — mirror di `ConnectDialog::accept()`.
- **Menu "Server" e toolbar**: nuovo menu top-level in `ui::app_menu` (prima di "Settings", mirror della
  posizione dell'originale), voci "Connect..."/"Disconnect" — solo queste due, il resto del menu
  `menuServer` originale (Informazioni/Cerca/Token di Accesso/Utenti Registrati/Lista Ban) resta fuori
  scope per gli STEP di amministrazione futuri. Icona "Disconnect" aggiunta anche nella toolbar
  mute/deafen di `ui::roster` (richiesta esplicita dell'utente), separata da un divisore verticale con
  padding (`ui::toolbar_divider`, estratto come componente riusabile — `gpui-component`'s `Divider` non
  esiste nella revisione git pinnata di questo progetto, verificato leggendo il sorgente vendorizzato).
  Icona vendorizzata `log-out.svg` (stile Feather, coerente con mic/volume già presenti).
- **Wiring rete**: `NetworkBridge::connect`/`disconnect` (esistenti da STEP 2, mai chiamati da nessuna UI
  fino ad ora) collegati direttamente ai pulsanti Connect/Disconnect. Le env-var temporanee
  `RUMBLE_AUTO_CONNECT_*` (STEP 2-6b) e le funzioni che le leggevano sono state rimosse per intero — il
  flusso reale le sostituisce, niente doppio percorso da mantenere. `scripts/run-with-certificate.sh`
  riscritto di conseguenza (non serve più bypassare la UI mancante).
- **Identità mancante a connect-time**: se il percorso salvato non risolve più (identità cancellata nel
  frattempo), errore visibile e connessione bloccata — non fallback silenzioso ad anonimo, stessa
  filosofia no-silent-degradation di STEP 7.7.
- Copertura test: 377 totali (359 pre-esistenti + 18 nuovi: 11 in `servers::tests` per `FavoritesStore`
  incluso lo stesso caso di atomicità cross-favorito di `identity::store`, 6 per `parse_mumble_url`, 1
  per la persistenza di `favorites`/`use_keychain_for_servers` in `state::settings`), tutti verdi; clippy
  pulito a parte l'avviso pre-esistente non correlato su `CodeBlock`. Verifica UI live: l'eseguibile è
  stato avviato con successo nel devcontainer (fallback software Vulkan) e direttamente sull'host, senza
  panic, ma senza poter confermare visivamente il rendering di finestra/menu/dialog per assenza di
  strumenti di screenshot in questa sessione — da verificare manualmente prima di considerare lo STEP
  definitivamente chiuso.

**Correzioni post-review (STEP 8, stessa sessione di test live dell'utente):**
- **Toggle Keychain spostato**: viveva dentro `ui::server_list` (la finestra usata per scegliere a quale
  server connettersi), spostato nella pagina "Servers" di `ui::settings` — stessa collocazione di ogni
  altro toggle di storage (`use_keychain_for_identities` in "Identity"), coerenza con quel precedente
  invece che un'eccezione. `SettingsWindow` guadagna `favorites_store`/`favorites`/`servers_error` con lo
  stesso self-heal "alla prima apertura" già usato per le identità; `ServerListWindow` si limita a leggere
  il toggle persistito (niente più migrazione propria).
- **"Add Favorite" non rispondeva al click — causa vera trovata solo dopo test live dell'utente**: primo
  tentativo di fix (lettura appunti sincrona in `FavoriteForm::new`, potenzialmente bloccante fino a 4s —
  vedi `gpui_linux::linux::wayland::clipboard::Clipboard::read`'s `PIPE_READ_TIMEOUT`) era un problema
  reale ma **non la causa di questo bug** — l'utente ha ricompilato e testato, il form continuava a non
  aprirsi, e lo stesso valeva per "Create new identity" in Settings (dialog completamente diverso, codice
  di STEP 7.1). Causa reale, trovata leggendo il codice sorgente/test del `gpui-component` vendorizzato:
  **`Root::render` non monta da solo il layer dei Dialog** — confermato dal commento della propria test
  fixture (`crates/ui/src/text/window_selection.rs`, `ModalScopeTestView`: "mounts the Dialog/Sheet layers
  (which `Root::render` does not mount itself)"). Ogni finestra avvolta in `Root::new(view, window, cx)`
  deve incorporare essa stessa `Root::render_dialog_layer(window, cx)` nel proprio albero di render, o
  ogni `window.open_dialog`/`open_alert_dialog` su quella finestra non fa assolutamente nulla di visibile
  — nessun panic, nessun log, il dialog semplicemente non finisce mai nell'albero che gpui disegna. Bug
  presente fin dal primissimo dialog di `rumble` (STEP 7.1's "Create new identity"), mai stato causato da
  STEP 8 — semplicemente nessun dialog era mai stato cliccato dal vivo prima d'ora. Fix: `.children(Root::
  render_dialog_layer(window, cx))` aggiunto al render di ogni finestra top-level che apre dialog/alert:
  `RumbleWindow` (main.rs, dialog di conferma link in chat), `SettingsWindow`, `ServerListWindow`. Il fix
  della lettura appunti asincrona resta (era comunque un rischio di freeze reale), ma non era la causa di
  questo report.
- **Server List all'avvio**: apriva solo da menu "Server" > "Connect...", ora si apre anche
  automaticamente subito dopo la finestra principale (dopo il wizard audio al primo avvio, stesso
  ordine), mirror di `mw->on_qaServerConnect_triggered(true)` chiamato incondizionatamente in
  `main.cpp` dopo `mw->showRaiseWindow()` nell'originale — un click in meno per connettersi.
- **Dialog aperto ma tagliato dalla finestra**: dopo il fix del layer, l'utente ha confermato via
  screenshot che il dialog "Add favorite" si apre correttamente ma il suo contenuto (`FavoriteForm`)
  eccede l'altezza della finestra "Server List" — niente scroll, niente modo di raggiungere Identity/
  bottoni OK-Annulla. Causa: `gpui_component::dialog::Dialog` dimensiona la propria card in base al
  contenuto (nessun `.max_h`/cap d'altezza sul widget stesso, verificato nel sorgente vendorizzato — solo
  `.w`/`.max_w` esistono), quindi con abbastanza campi la card cresce oltre il bordo della finestra senza
  che ridimensionare/scrollare la finestra abbia alcun effetto (il dialog è un overlay ancorato al
  viewport, non un figlio del contenuto scrollabile). Fix: `FavoriteForm::render` ora è essa stessa
  `.id(...).max_h(px(360.0)).overflow_y_scroll()` — vincola la propria altezza indipendentemente dalla
  finestra, così lo scroll interno che `Dialog` già predispone per i propri figli (`overflow_y_scrollbar()`,
  mai attivato prima perché niente sopra era mai più basso del contenuto) scatta davvero. Finestra "Server
  List" anche allargata di default (560×480 → 560×640) per rendere lo scroll un'eccezione, non la norma.
- **Nessun tasto "Save"/"Add" visibile (solo Invio salvava)**: stessa famiglia di bug del layer mancante,
  trovata subito dopo — `gpui_component::dialog::Dialog::render` mostra un footer con bottoni **solo se**
  si chiama esplicitamente `.footer(...)`; `.button_props(...)`/`.on_ok(...)` da soli collegano *solo* le
  scorciatoie da tastiera (Invio/Esc → azioni `ConfirmDialog`/`CancelDialog`), nessun bottone finisce mai
  nell'albero (verificato nel sorgente: l'unico punto che aggiunge bottoni è `.when_some(self.footer, ...)`,
  `None` di default). `AlertDialog` (usato dalla conferma "Remove favorite?") se la costruisce da sé
  internamente tramite un metodo `pub(crate)` non esportato (`DialogButtonProps::render_ok`/
  `render_cancel`, invisibile fuori da `gpui_component`) — ecco perché *quel* dialog i bottoni li ha
  sempre avuti. Bug presente in **tutti e quattro** i `window.open_dialog` dell'app, non solo in questo:
  "Add/Edit favorite" (`ui::server_list`), "Create new identity"/"Import from file" (`ui::settings`),
  conferma apertura link esterno (`ui::chat`, dalla STEP 5.2 — mai notato perché quel dialog si apre solo
  cliccando un link). Fix: nuovo helper condiviso `ui::dialog_footer(ok_label, DialogOk)` (Cancella +
  bottone primario, `ui::DialogOk = Rc<dyn Fn(&mut Window, &mut App) -> bool>` condiviso tra la
  scorciatoia da tastiera e il click) usato in tutti e quattro i punti — ognuno ora mostra "Add"/"Save"
  (preferiti), "Create" (identità), "Import" (backup), "Open" (link).
- **Connessione con identità selezionata falliva silenziosamente in anonimo**: l'utente riusciva ormai ad
  aprire/compilare/salvare il form, ma alla connessione il server rifiutava con `WrongUserPw` ("Wrong
  certificate or password for existing user") nonostante avesse selezionato la propria identità admin nel
  picker. Il log di debug (`RUST_LOG=rumble=debug`, fornito dall'utente) ha mostrato la riga decisiva:
  `connecting to ... as "nico9889" anonymously` — nessun certificato veniva inviato affatto. Causa:
  `open_favorite_dialog` leggeva `entity.read(cx).identities`, uno snapshot preso una sola volta alla
  costruzione di `ServerListWindow` — e questa finestra ora si apre automaticamente all'avvio (fix di
  poco fa in questa stessa sessione), quindi quello snapshot può restare congelato per tutta la sessione:
  un'identità creata *dopo* l'avvio (via Settings) non compariva mai nel picker di quella stessa finestra
  rimasta aperta, quindi non poteva mai essere effettivamente selezionata per quanto il click sembrasse
  funzionare. Fix: `open_favorite_dialog` ora rilegge le identità fresche direttamente da
  `IdentityStore::list()` ogni volta che il dialog si apre, invece di fidarsi della cache; il campo
  `ServerListWindow::identities`, diventato inutile, è stato rimosso.
- **L'errore persisteva anche dopo il fix precedente**: l'utente ha ri-editato il preferito e riselezionato
  l'identità, ma la connessione falliva ancora — a quel punto ha chiesto se l'identità fosse legata al
  server anche nel client originale. Verificato nel sorgente (`ServerHandler.cpp:448-453`,
  `Settings.h:531`): **no** — l'originale usa un'unica identità globale (`Settings::kpCertificate`,
  impostata una sola volta dal `CertWizard`) per ogni connessione, nessun concetto di identità per-server.
  `identity_path` per-preferito è un'aggiunta rumble-only (decisa nel grilling di STEP 8), ma un preferito
  senza una scelta esplicita si connetteva sempre in anonimo invece di ricadere sull'identità globale
  attiva come farebbe l'originale — facile da non notare (un'identità creata dopo il preferito, o
  semplicemente dimenticarsi il passo aggiuntivo del picker), e degradava silenziosamente un account
  autenticato via certificato ad anonimo invece di segnalarlo. Su richiesta esplicita dell'utente (via
  `AskUserQuestion`): `ServerListWindow::connect_to` ora ricade sull'identità globale attiva
  (`Settings::active_identity_path`) quando il preferito non ne ha una propria assegnata, **mantenendo**
  la possibilità di scelta esplicita per-preferito (come richiesto, non solo fallback silenzioso) — e per
  evitare che l'identità effettivamente in uso resti opaca, il bottone "None (anonymous)" nel picker è
  diventato dinamico: mostra "Use global identity (nome)" o "Use global identity (none set — connects
  anonymously)" a seconda di cosa c'è effettivamente impostato in Settings > Identity in quel momento.
- Verifica: 377 test (invariati), clippy pulito (a parte `CodeBlock` pre-esistente). Eseguibile avviato
  nel devcontainer con fallback software Vulkan: nessun panic all'avvio (incluso il nuovo
  `ui::server_list::open` automatico). Interazione con click reale confermata dall'utente in prima persona
  (non riproducibile in autonomia in questa sessione: nessun `xdotool`/`ydotool` funzionante nel
  devcontainer — manca il socket X11, `/dev/uinput` non è passato al container; screenshot via `grim`
  fallito perché il compositor dell'utente non supporta `wlr-screencopy-unstable-v1`) — tutte e tre le
  cause reali (layer non montato, form senza cap d'altezza, footer senza bottoni) sono state diagnosticate
  leggendo il sorgente vendorizzato di `gpui-component`/`gpui`, poi confermate dal test live dell'utente.

### STEP 8.1 — Menu contestuali roster/canale/log — inserito via `/grill-me` — ✅ fatto (vedi `STEP_8.1_menu_contestuali.md`)
Aperto dopo un gap analysis dedicato (confronto pedissequo di `mumble/src/mumble/MainWindow.cpp`'s `qmUser`/
`qmChannel`/`qmListener`/`qteLog` context menu contro `rumble/crates/rumble/src/ui/*.rs`): `rumble` non ha
**alcun** menu contestuale su roster (righe utente/canale) né sul log — l'unico `ContextMenuExt` esistente in
tutto il crate è quello sulle immagini in chat (STEP 5.8). Eseguito **prima** di STEP 9 (non ancora iniziato
al momento dell'apertura di questo step) nonostante il numero decimale — da qui "STEP 8.1", non "9.5".

**Confine di scope rispetto a STEP 11** ("Amministrazione server avanzata"): dentro questo STEP solo le azioni
che richiedono un solo delta protobuf (pattern già stabilito `ConnectionCommand` → `UserState`/`UserRemove`/
`TextMessage` → `Connection::send_raw`, verificato identico a `SetSelfMute`/`MoveToChannel` esistenti — nessun
nuovo lavoro di protocollo pesante) o solo stato client-side, senza nuovi dialog complessi. Il resto (ACL
editor, gestione struttura canali, Register, Friend list, Comment/Avatar, User Information, ban list
completa) resta STEP 11, ma **compare già in questo STEP come voce di menu disabilitata** (stub, stessa
posizione di Qt, nessun tooltip/segnale oltre lo stato disabilitato) — evita di dover ritoccare la struttura
del menu a ogni pezzo di STEP 11 futuro.

**Menu utente** (dentro lo scope): Join (vai al canale dell'utente), Move Here (richiede permesso `Move`),
Kick (dialog "reason"), Ban **semplificato** (stesso dialog di Kick con un flag ban — non il `BanDialog`
completo con IP/durata/lista ban esistenti, quello resta STEP 11), Mute/Deafen server-side (admin), Priority
Speaker (toggle), Local Mute/Local Ignore/Local Ignore TTS (client-side), slider volume locale per-utente,
Local Nickname, messaggio privato 1:1. **Stub disabilitati** (STEP 11): View/Set/Reset Comment, Reset
Avatar, User Information, Register, Friend Add/Update/Remove. **Local Ignore TTS è anch'esso uno stub**
nonostante la TTS non esista affatto ancora in `rumble` (STEP 14, non STEP 11) — su richiesta esplicita
dell'utente, a differenza delle altre voci deferite che almeno hanno un target STEP vicino.

**Menu canale** (dentro lo scope): Join (anche da menu, non solo doppio click già esistente da STEP 5.5),
Toggle Channel Listening (solo voce con segno di spunta nel menu — **nessun nodo virtuale "listener" nel
tree** come in Qt, vedi nota aperta sotto), Copy URL, messaggio a canale arbitrario (opzione "tree"/
ricorsivo), Hide/Pin (filtro client-side sull'albero). **Stub disabilitati** (STEP 11): Add sub-channel, ACL
editor, Remove channel, Link/Unlink/Unlink All.

**Menu log/chat**: nuovo context menu con Copy + Select All (coerenza con lo "standard menu" di Qt, anche se
la selezione via trascinamento + Ctrl/Cmd+C esiste già da STEP 5.5) più **Clear** (pulisce il log, esegue
subito senza dialog di conferma — mirror esatto di Qt, che non chiede conferma per questa azione).

**Permessi**: nessun permission-tracking locale in questo STEP (`librumble` decodifica già `PermissionQuery`
da STEP 5.7 ma "nessun consumatore" lato `rumble`) — le voci reali sono **sempre visibili/abilitate**
(salvo disabilitazioni client-side ovvie, es. Kick/Ban/Move su se stessi), il server rifiuta e l'errore
arriva visibile in chat con lo stesso meccanismo di `PermissionDenied` già cablato (STEP 4/5.5) —
"no-silent-degradation", filosofia già consolidata nel progetto. Permission-tracking reale rimandato,
probabilmente a STEP 11 (dove servirebbe comunque per l'ACL editor).

**Stato locale per-utente** (Local Mute/Local Ignore/Local Ignore TTS/Local Nickname): nuovo campo in
`state::Settings`, mappa hash-certificato → `LocalUserPrefs { local_mute, local_ignore, local_ignore_tts,
nickname }`, persistita nello stesso TOML esistente (save-on-change, stesso pattern di `favorites` — non un
file/store dedicato come `IdentityStore`, qui non c'è materiale sensibile). Utente senza hash (anonimo):
stato tenuto solo in sessione, mai persistito, messaggio di sistema equivalente a `logChangeNotPermanent`
di Qt.

**Local Mute reale** (silenzia davvero l'audio, non solo preferenza visiva — verificato in `audio/mixer.rs`/
`audio/jitter.rs` che oggi il `Mixer` somma indiscriminatamente tutti gli speaker nel `JitterBuffer`,
indicizzato per `session_id`, nessun filtro esistente): nuovo `ConnectionCommand::SetLocalMute { session,
muted }` aggiorna un `HashSet<u32>` interno a `drive_connection` (stesso thread che possiede già il
`JitterBuffer` — **nessun `Arc<Mutex<>>` nuovo**, coerente con la preferenza per canali/single-owner del
progetto) consultato da `Mixer::render`/`JitterBuffer::render_into` per saltare quello speaker.

**Messaggi privati/a-canale**: riusano il motore di compose Markdown+HTML esistente (STEP 5), non un input
di testo semplice (Qt stesso usa un editor rich-text nel dialog `TextMessage`, non plain text). Appaiono
**inline nello stesso log principale** (nessuna finestra/tab separata per conversazione, mirror di Qt), con
prefisso "To/From \<nome\>" (privati) / "To #\<canale\>" (+ "(Tree)" se ricorsivo) **cliccabile** con lo
stesso meccanismo `clientid:`/`channelid:` già esistente (STEP 5.5) per selezionare nel tree.

**Rete**: ogni azione di questo STEP segue il pattern `ConnectionCommand` → costruisci il delta protobuf →
`Connection::send_raw` — `UserState` per Move/Mute/Deafen/PrioritySpeaker/Channel-Listening, `UserRemove`
per Kick/Ban, `TextMessage` per messaggi privati/a-canale. Verificato che `UserRemove`/`BanList` sono già
decodificati lato `librumble` (`message.rs`) — nessun gap di protocollo da colmare a monte.

**Fuori scope, note aperte esplicite per il futuro** (da non perdere):
- **Sanitizzatore HTML in ricezione non supporta `<ul>/<ol>/<li>`** — ✅ **fatto (2026-07-30, post-STEP-9)**:
  verificato leggendo `Log::validHtml` (`mumble/src/mumble/Log.cpp:642`) che il client Qt **non ha affatto
  un sanitizzatore ad allowlist di tag** — carica l'HTML in un vero `QTextDocument` (motore Rich Text
  nativo di Qt) e controlla solo lo schema dei link (`allowedSchemes()`) e la dimensione renderizzata
  massima; qualunque tag del sottoinsieme Rich Text di Qt (liste, tabelle, header, ecc.) passa intatto.
  `chat::sanitize` di `rumble` aveva invece un allowlist scritto a mano che riconosceva solo bold/italic/
  color/link/immagine — un `<ul>/<li>` in arrivo da un bot o un altro client veniva silenziosamente perso.
  Né `Markdown.cpp` né il compose box originale (`RichTextEditor`, verificato anche quello) offrono un modo
  di *comporre* una lista, quindi il gap riguardava solo la ricezione/rendering, non l'invio — non
  implementato lato composer. Annotato su richiesta esplicita dell'utente durante STEP 8.1 (fuori tema
  rispetto ai menu contestuali di quello STEP), poi effettivamente richiesto e implementato dopo STEP 9:
  nuovo `Block::List { ordered, items }` in `chat::model` (ogni `<li>` sono inlines piatti, nessun blocco
  annidato, stessa scelta di `Block::Blockquote`), riconosciuto da `chat::sanitize` solo a livello
  top-level (stesso scoping di `h1`-`h6`/`blockquote`/`pre`), renderizzato in `ui::chat` con un marcatore
  (`•` o `N.`) per riga. 6 nuovi test (`chat::model`, `chat::sanitize`).
- **Nodo "Listener" nel tree** (rappresentazione dei canali attualmente in ascolto, con proprio menu
  contestuale — slider volume dedicato + "smetti di ascoltare"): Qt lo rappresenta come nodo virtuale
  separato nell'albero; il tree model di `rumble` (`ui::roster`) non ha alcun concetto simile oggi.
  Introdurlo è lavoro sul modello dati dell'albero, non solo sul menu — rimandato, questo STEP porta solo
  il toggle nel menu del canale (segno di spunta, nessun nodo/slider dedicato).
- **Kick/Ban con `BanDialog` completo** (IP/durata/gestione lista ban esistenti), **ACL editor**, **gestione
  struttura canali** (add/remove/link/unlink), **Register**, **Friend list**, **Comment/Avatar** (view/set/
  reset), **User Information** — deferiti a STEP 11, già presenti come stub disabilitati in questo STEP.

### STEP 8.2 — Giro di bugfix da uso reale post-STEP-8.1 — inserito via `/grill-me` — ✅ fatto (vedi `STEP_8.2_bugfix_round.md`)
Aperto da una lista di 10 segnalazioni dell'utente dopo aver usato dal vivo il client con STEP 8.1
completato, con una sessione `/grill-me` dedicata (indagine nel codice prima di ogni domanda, come per
STEP 8.1). Due bug si sono rivelati più seri di come inizialmente descritti (self-mute non fermava
davvero la trasmissione audio; il preset "Ultra" falliva per un vincolo reale di libopus, non un bug
del wrapper). Dettagli completi in `STEP_8.2_bugfix_round.md`.

### STEP 8.3 — Correzioni da review architetturale (pinning TLS, pulizia roster, igiene dei segreti, allocazioni percorso voce) — ✅ fatto (vedi `STEP_8.3_pinning_tls_e_correzioni.md`)

Aperto da una review architetturale completa di `rumble`+`librumble` (non da un giro di uso dal vivo), chiesta
esplicitamente dall'utente. La maggior parte del codice è risultata già idiomatica; questo STEP ha raccolto e
corretto le poche reali individuate. Il rilievo più grave — nessun pinning/TOFU del certificato server, MITM
completo possibile su ogni connessione — ha richiesto una sessione `/grill-me` dedicata (unica con scelte di
design aperte): risolto con un nuovo `net::trust_store::TrustStore` (SHA-256, chiave `host:porta` letterale,
non Keychain), meccanismo fail-fast + riconnessione-dopo-accettazione (confermato fedele al comportamento
reale dell'originale, non solo una semplificazione lato rumble), e una finestra dedicata `ui::cert_trust`
(non l'overlay `AlertDialog`, che si è trovato clippare su una finestra ospite stretta). Le altre correzioni
(cascata di rimozione canale con verifica sottoalbero occupato, walk iterativo del canale tree, `Debug`
redatto su `ConnectParams`, `zeroize` sul materiale chiave, buffer di scratch riusabili nel percorso Opus)
non hanno richiesto scelte di design. Dettagli completi, incluse le decisioni della sessione `/grill-me` e il
giro di `/simplify` post-implementazione, in `STEP_8.3_pinning_tls_e_correzioni.md`.

**Rilievi minori, facoltativi — da valutare solo incidentalmente, se capita di toccare quei file per altri
motivi, non giustificano uno STEP dedicato**: contatore di duplicati mancante in `JitterBuffer::push`
(`jitter.rs:133`, oggi innocuo perché OCB2 rigetta già i duplicati a livello wire); `net::voice.rs:847`'s
`frame_number += step` non `wrapping_add` (a `u64` non è un bug reale, solo incoerenza con la disciplina
`wrapping_*` usata altrove); `tcp::read_frame` (`tcp.rs:141`) alloca un `Vec` per frame TCP (rilevante solo
per il fallback `UDPTunnel`). Nessun target `cargo-fuzz` esiste in nessuno dei due workspace: se in futuro se
ne vuole introdurre uno, i due più preziosi restano `message::read_message` e `udp::decode` in `librumble`
(entrambi decodificano byte grezzi non fidati, e sono già risultati puliti a un audit manuale — un harness
servirebbe soprattutto contro regressioni future, non un difetto noto oggi).

### STEP 9 — Impostazioni & persistenza config — pianificato via `/grill-me` (2026-07-30) — ✅ fatto (vedi `STEP_9_impostazioni_e_persistenza_config.md`)

Selezione dispositivi audio (fatto, STEP 7.1 + 7.2's selezione backend) non va ripetuta qui. Scope
definito in una sessione di grilling dedicata dopo la chiusura di STEP 8.3, un unico STEP con un commit
separato per area (non sotto-STEP numerati come 7.1-7.7: qui tutto lo scope nasce dalla stessa sessione,
non da richieste emerse in momenti diversi).

**A. Framework di scorciatoie locali, generale e unificato** — sostituisce interamente il singolo
binding PTT di STEP 7.2.
- Nuovo `ShortcutAction` enum a variante fissa, ciascuna con un `TriggerKind` (`Hold` o `Press`) deciso
  dal codice, non configurabile dall'utente. Assorbe anche il PTT esistente — non resta un campo a
  parte, un solo meccanismo di binding per ogni azione.
- v1: `PushToTalk` (Hold, esistente, migrato), `MuteSelf`, `DeafenSelf`, `ToggleTalkingUi`,
  `ServerDisconnect`, `OpenSettings` (Press), più `CycleTransmitMode` (Press, cicla
  Ptt→Voice→Continuous). Niente varianti dirette `UsePushToTalk`/`UseContinuous`/`UseVAD` dell'originale
  — ridondanti col dropdown di modalità già esistente sulla pagina Voice.
- Storage: `Settings::shortcuts: BTreeMap<ShortcutAction, KeyCombo>` (solo le azioni effettivamente
  bindate), sostituisce `Settings::ptt_key`. **Nessuna migrazione dal vecchio `ptt_key`** (decisione
  esplicita dell'utente: il progetto non è ancora rilasciato) — solo `PushToTalk → f8` resta
  preimpostato come oggi, le altre azioni partono sbindate, stesso comportamento "nessun default"
  dell'originale per `MuteSelf`/`DeafenSelf` (verificato: `MainWindow.cpp:240-247` le costruisce con un
  `0` finale).
- Pagina "Shortcuts": una riga `KeystrokeCapture` per azione (il widget era già pensato per questo
  riuso, vedi il suo doc comment in `ui::keystroke_capture`). Catturare una combinazione già assegnata a
  un'altra azione apre un `AlertDialog` di conferma ("già usata da X — riassegnare a Y?"); confermando,
  il vecchio binding viene rimosso — un solo proprietario per combinazione, mai dispatch multiplo sulla
  stessa combo.
- **Soppressione totale durante digitazione**: nessuna scorciatoia (PTT incluso) scatta mentre un
  widget di testo ha il focus da tastiera (box di composizione chat, o un `Input` in un dialogo/Settings
  aperto) — nessuna eccezione per i modificatori. Decisione presa dopo aver verificato che
  `InputState::on_key_down` (`gpui-component`, checkout pinnato `bc174a7`) non chiama mai
  `stop_propagation`, quindi ogni tasto digitato in chat raggiungerebbe comunque il listener di
  `RumbleWindow`; e dopo aver verificato che una validazione "questo tasto produce testo?" al momento
  della cattura non è dimostrabile completa per ogni layout/IME (in particolare la composizione IME per
  CJK) leggendo solo il sorgente — va quindi risolta strutturalmente lato focus, non per singolo tasto.

**B. Preferenze UI**
- Selettore di tema (i 22 temi built-in di `gpui-component`, già caricati in `ThemeRegistry` da
  STEP 5.9 in attesa di questa STEP).
- Always on top: on/off semplice (l'originale ha 4 stati legati alla "minimal view", che `rumble` non
  ha).
- Ricorda dimensione/posizione finestra tra un riavvio e l'altro.
- Conferma prima di uscire mentre connessi a un server — versione semplificata del "Quit behavior" a 5
  stati dell'originale (gli altri stati dipendono dalla tray icon, non ancora presente in `rumble`).
- **Esplicitamente non-goal** (non in `MISSING_FEATURES.md` — sono scelte architetturali già prese, non
  gap da recuperare): le modalità di layout Hybrid/Custom/Stacked/Classic dell'originale (sostituite dai
  pannelli ridimensionabili fissi di `gpui`, dalla STEP 4); il menu "Developer" (sostituito da
  `RUST_LOG`/`tracing`); la stringa di separazione gerarchia canali e "mostra menu contestuale nella
  menu bar" (dettagli cosmetici Qt-specifici, valore basso).

**C. Robustezza configurazione corrotta**
- `SettingsStore::open()`: se il parsing di `settings.toml` fallisce, il file corrotto viene rinominato
  in `settings.toml.bck` (sovrascrivendo un eventuale backup precedente — non si accumula uno storico),
  e si riparte da `Settings::default()`. **Nessun recupero selettivo dei campi "fondamentali"
  (es. `active_identity_path`, `favorites`) in questo STEP** — rimandato esplicitamente su richiesta
  dell'utente; non è un gap di parità con l'originale, resta solo annotato come scope aperto nel
  riepilogo dello STEP, non in `MISSING_FEATURES.md`.

**D. Formato/percorso config per-OS**
- Nessuna domanda di design aperta: `directories::ProjectDirs` + TOML restano la scelta, cross-platform
  per costruzione (già usati da `Settings`/`IdentityStore`/`FavoritesStore`). Resta solo da **verificare
  dal vivo su Windows/macOS** quando disponibile (oggi verificato solo su Linux) — non blocca la
  chiusura dello STEP.

### STEP 9.1 — Wrapping del testo nelle bolle di chat, cap di larghezza relativo al pannello — ✅ fatto (vedi `STEP_9.1_wrapping_bolla_chat.md`)
Aperto da una segnalazione diretta con screenshot: liste/righe lunghe sforavano il bordo della bolla
invece di andare a capo. Sessione `/grill-me`: fix generale (non solo liste), nessun lavoro extra per
token senza spazi (`gpui`'s `LineWrapper` spezza già a metà parola), cap di larghezza reso relativo al
pannello (`max_w_1_2()`, fino al 50%, non un valore fisso in pixel — cambiato a metà STEP su richiesta
esplicita). **Due tentativi falliti prima di quello corretto**: il primo (`min_w_0()` applicato ovunque
nella catena bolla→documento→blocchi→liste, seguendo alla lettera il pattern di `gpui-component`'s
`text/node.rs` per liste) ha introdotto un bug reale trovato dall'utente dal vivo — ogni bolla collassava
alla larghezza minima indipendentemente dal contenuto, mai esercitato dai test esistenti (nessuno
verificava una dimensione di layout *reale*, solo struttura dati). Bisecato con un nuovo test automatico
che legge bounds reali via `cx.debug_bounds` attraverso l'intera gerarchia di finestra vera (`RumbleWindow`
con `h_resizable` roster/chat, non `ChatView` isolata) — causa isolata a `min_w_0()` messo anche sulla riga
`h_flex`, non solo sulla colonna `flex_1()` che lo richiede davvero. 475 test totali (da 473), clippy
pulito. Nuova infrastruttura di test riusabile: `debug_selector` su `chat-bubble-{index}`/`chat-log`.

### STEP 10 — Packaging cross-platform
Build e pacchettizzazione Windows/Linux/Mac, icone, hardening per release
v1.

## STEP — post-v1 (ordine di priorità)

Ognuno di questi richiede una sessione `/grill-me` dedicata prima di
iniziare, essendo design ancora completamente da definire.

11. **Amministrazione server avanzata**: ACL editor, ban list, registrazione
    utenti, editing (non solo lettura). **Nota di design aperta** (dal giro
    di bugfix post-STEP-8.1): l'utente ha segnalato che avere sia "Link"
    che "Unlink" come voci separate nel menu contestuale del canale non ha
    molto senso — verificato che Qt fa esattamente lo stesso (entrambe
    sempre presenti, abilitate solo dal permesso ACL, non dallo stato di
    link reale, `MainWindow.cpp:2701-2706`), quindi lo STEP 8.1 corrente
    resta fedele all'originale con i due stub separati. Da rivalutare qui,
    quando queste voci diventano reali, se valga la pena consolidarle
    (es. un'unica voce che cambia testo in base allo stato, o un
    sottomenu) invece di replicare pedissequamente Qt.
12. **Scorciatoie globali**, con supporto Wayland su Linux.
13. **Registrazione audio** delle conversazioni.
14. **Text-to-Speech** per messaggi/eventi.
15. **Audio posizionale** — da ridefinire senza il sistema plugin escluso.

L'**overlay in-game resta permanentemente fuori scope** (sostituito dalla
Talking UI, già in v1 — STEP 7).

## Decisioni tecniche registrate (log sintetico della sessione di grilling)

| Area | Decisione |
|---|---|
| Workspace | `rumble/` separato, `librumble` come path-dependency |
| GUI | `gpui` + `gpui-component` (crates.io, versioni esatte pinnate — vedi STEP 1) |
| Log/rich-text | Subset HTML custom-sanitizzato, no WebView, no JS |
| Voce — assemblaggio | `VoiceSession` in `librumble` (STEP 6a), I/O in `rumble` (STEP 6b) |
| DSP voce | **Rivisto in STEP 6c**: `sonora`/`sonora-agc2` (Rust puro), non più `webrtc-audio-processing` (nessun VAD, build rotta su Windows — vedi STEP 6c) |
| Runtime async | Tokio dedicato su thread separati + canali verso executor gpui |
| Markdown input | Porting comportamento `Markdown.cpp`, Invio/Ctrl+Invio come originale, no content-sniffing |
| Newline in chat | Fix: singolo newline → `<br/>` (deviazione intenzionale, UX) |
| Immagini in chat | Vincolate alla larghezza del box, niente overflow; viewer fullscreen zoom/pan al click (fix rispetto all'originale) |
| Suoni notifica | `rodio`, stream separato da voce; pacchetto sostitutivo in `assets/sounds/`, cablato incrementalmente STEP per STEP |
| Overlay | Fuori scope permanente, sostituito da Talking UI (v1) |
| Audio posizionale | Fuori scope v1 (dipende da plugin esclusi), STEP futuro 15 |
| Plugin | Esclusi permanentemente |
| Git | Repo locale indipendente, commit minimo per STEP |
| Test unitari | Copertura almeno parziale per STEP, dichiarata onestamente nel riepilogo; ambiti UI/hardware esentabili |
