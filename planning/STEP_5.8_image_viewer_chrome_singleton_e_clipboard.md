# STEP 5.8 — Image viewer: chrome, singleton, salva/copia

Sessione `/grill-me` esplicita, innescata da tre bug reali segnalati dall'utente sul viewer immagini
di STEP 5 ("pieno schermo" non lo era, nessuna decorazione/chiudibilità, dialog multipli), poi
allargata (con un'immagine di riferimento di Telegram) a un rifacimento completo del viewer.

## Bug originali e causa

- **Non a pieno schermo**: `open()` apriva sempre `WindowBounds::Windowed` con dimensioni
  `clamp(320..1280, 240..900)` centrate — il commento del modulo diceva "Full-screen" ma non lo era
  mai stato.
- **Nessuna decorazione/chiusura/minimizzazione**: su Wayland `gpui` usa decorazioni *client-side* di
  default — è l'app a dover disegnare la propria barra del titolo, come fa già `RumbleWindow` con
  `TitleBar`. `ImageViewer::render` non disegnava alcuna UI di questo tipo.
- **Dialog multipli**: `open()` chiamava sempre `cx.open_window(...)` incondizionatamente, nessuno
  stato ricordava un viewer già aperto.

## Decisioni chiave (con verifica diretta dei sorgenti `gpui` 0.2.2, non per assunzione)

- **Non fullscreen OS nativo** (`WindowBounds::Fullscreen`): quella modalità non supporta in modo
  affidabile la minimizzazione. Invece: finestra `Windowed` dimensionata sul display corrente
  (`window.display(cx)`, stesso monitor della finestra principale), `titlebar: None`,
  `window_decorations: Some(WindowDecorations::Client)`, sfondo `WindowBackgroundAppearance::Transparent`
  per il backdrop nero all'80% (`rgba(0x000000cc)`) — confermato supportato sia da Wayland sia da X11.
- **Pulsanti disegnati da noi**, non decorazioni native: `Window::minimize_window()`/`zoom_window()`/
  `remove_window()` sono richiamabili dall'interno della finestra stessa (verificato leggendo
  `platform.rs`/`window.rs`), esattamente il meccanismo del riferimento Telegram.
- **Singolo viewer riciclabile**: `Global` `ImageViewerState { handle: Option<WindowHandle<ImageViewer>> }`
  — `WindowHandle` è `Copy` (deriva da `AnyWindowHandle: Copy, Clone, PartialEq, Eq, Hash`), non un
  riferimento; `.update()` torna `Result`, quindi un handle di una finestra già chiusa fallisce in modo
  pulito invece che andare in panic — nessuna violazione dei principi Rust. Immagine diversa → ricicla
  (`ImageViewer::set_image`, zoom/pan resettati); stessa immagine già mostrata → nessuna azione
  (`reuse_action`, logica pura testata); handle morto → apre una nuova finestra.
- **Immagine centrata all'apertura**: `centered_pan` (logica pura testata) — la vecchia finestra era
  quasi della dimensione dell'immagine per cui pan=(0,0) sembrava centrato per coincidenza; ora la
  finestra è grande quanto il display, serve calcolarlo davvero.
- **Fuori scope, confermato esplicitamente**: filmstrip di miniature e navigazione precedente/
  successiva del riferimento Telegram — `rumble` non ha un concetto di galleria, ogni immagine in chat
  è indipendente.

## Menu contestuale (nuovo) — chat e viewer

`gpui_component::menu::ContextMenuExt` (mai usato prima in questo codebase) su entrambi i punti:
l'elemento immagine in `ui::chat` e la root di `ui::image_viewer::ImageViewer`, tramite un unico
modulo condiviso `ui::image_actions` (niente duplicazione tra i due punti).

- **Salva immagine**: `App::prompt_for_new_path` (portale nativo XDG, verificato funzionante su
  Wayland/X11 via `ashpd`), cartella di partenza `directories::UserDirs::picture_dir()` con fallback
  alla home, nome suggerito `image.<ext>` (`ImageMime::extension()`, nuovo, testato) — le immagini
  arrivano come `data:` URI senza nome proprio.
- **Copia immagine**: nuova dipendenza **`arboard = "3.6"`** (default features, solo X11/XWayland).
  Verificato **due volte** che `gpui` non risolve questo caso da solo: né alla `0.2.2` pubblicata né
  a `git` HEAD di `zed-industries/zed` — `write_to_clipboard` offre ancora solo mime testuali su
  entrambi i backend Linux (letto `wayland/client.rs`/`x11/client.rs` sia nella versione vendorizzata
  sia su GitHub `main`); l'infrastruttura immagini esiste (`read_image`, `set_image`) ma non è
  collegata al percorso di scrittura. `arboard` bypassa del tutto il clipboard di `gpui`, licenza
  `MIT OR Apache-2.0`, dipendenze Linux pure Rust (`x11rb`), nessuna libreria di sistema nuova nel
  devcontainer. Decodifica a RGBA8 via il crate `image` (già dipendenza) prima di scrivere sul
  clipboard, dato che `arboard::ImageData` vuole pixel grezzi, non il blob codificato.
- Icona "download" nuova (`assets/icons/rumble/download.svg`, stile Lucide come `mic.svg`/
  `volume-2.svg`): `gpui-component`'s `IconName` non ha un'icona salva/download adatta (controllato
  l'intero enum). `IconName::WindowClose`/`WindowMaximize`/`WindowMinimize`/`Copy` invece esistono già,
  riusate direttamente.

## Vedi anche STEP 5.9

Durante questa sessione l'utente ha chiesto di verificare se la versione `git` di `gpui`/
`gpui-component` risolvesse il gap del clipboard (non lo risolve, vedi sopra) e ha comunque deciso di
pianificare la migrazione come STEP separato — vedi `PLAN.md`'s STEP 5.9. Registrata lì anche una nota
aperta, riportata dall'utente senza riverifica diretta in questa sessione: il bug delle emoji
(STEP_5.6b) non risulta risolto nemmeno all'ultima `gpui` (verificato dall'utente su Zed Editor
stesso).

## Correzione post-verifica dal vivo: fullscreen reale, non `Windowed` sul display

Il primo giro (sopra) apriva `WindowBounds::Windowed` dimensionata sui bound del display, sul
presupposto — mai verificato — che il vero fullscreen OS rompesse la minimizzazione. Provato dal vivo,
la finestra non copriva lo schermo. Causa reale (letta nei sorgenti `gpui`, non ipotizzata): **Wayland
non permette a un client di posizionare la propria finestra in coordinate assolute** (limite del
protocollo `xdg_shell`, non di `gpui`) — `Windowed(bounds)` può al più chiedere una *dimensione*, mai
una *posizione*, quindi il compositor piazzava la finestra dove voleva lui. Rileggendo
`platform/linux/wayland/window.rs` è emerso anche che il presupposto iniziale era infondato:
`minimize()` e `toggle_fullscreen()` sono due richieste `xdg_toplevel` indipendenti, nessun conflitto
nel codice. Fix: `WindowBounds::Fullscreen` (che internamente chiama `Window::toggle_fullscreen`, vedi
`window.rs:1002`), l'unico modo corretto di ottenere una copertura reale dello schermo su Wayland. Il
pulsante "massimizza" ora chiama `window.toggle_fullscreen()` invece di `zoom_window()` (maximize
nativo, uno stato diverso dal fullscreen), con icona che cambia in base a `window.is_fullscreen()`.

Correlato: la centratura dell'immagine (`centered_pan`) leggeva `Window::viewport_size()` in modo
sincrono subito dopo `open_window` — ma la `configure` di Wayland che conferma le dimensioni reali del
fullscreen arriva in modo asincrono, quindi quella lettura poteva essere ancora quella pre-fullscreen.
Spostata al primo `render()` (che gira sempre dopo che il layout si è assestato), tramite un flag
`centered: bool` che impedisce di ricentrare a ogni frame durante un trascinamento.

## Zoom con gesture trackpad (pinch): non supportato, verificato upstream

Segnalato dall'utente come non funzionante. Verificato con una ricerca diretta nell'intero sorgente di
`gpui` 0.2.2 (`grep` su "pinch"/"magnif"/"gesture", zero risultati su qualunque piattaforma, inclusa
`NSEvent.magnification` lato macOS) e nel protocollo Wayland (nessun binding a
`zwp_pointer_gesture_pinch_v1`/`wp_pointer_gestures`): **il vero gesto pinch (due dita che si
allontanano) non genera alcun evento in `gpui`**, su nessun backend — non è un bug di `rumble`, non c'è
nulla da implementare lato applicazione. Non risulta aggiunto nemmeno a `git` HEAD (ricerca rapida su
`zed-industries/zed`, nessun risultato per "magnify"/"pinch" in `gpui_linux`). Lo zoom con la
*rotellina/scroll a due dita* (gesto diverso dal pinch) invece è già gestito da `on_scroll_wheel` fin
dal primissimo viewer di STEP 5, senza modifiche in questo giro — non richiede il tasto Ctrl, qualunque
scroll verticale zooma.

## Correzione post-verifica dal vivo, seconda tornata: `Maximized` non `Fullscreen`, zoom centrato

La prima correzione (sopra) sostituì `Windowed` con `WindowBounds::Fullscreen`, ma dal vivo la finestra
restava sempre grande quanto lo schermo — il tasto "Massimizza" cambiava solo la trasparenza dello
sfondo, non le dimensioni. Causa reale: il vero fullscreen OS è per design un possesso esclusivo dello
schermo da parte del compositor — blocca resize/drag interattivi, non quello che serve a una finestra
che deve comunque comportarsi come una finestra normale (l'utente ha suggerito correttamente il
confronto con Telegram/Qt6, che riesce a riempire lo schermo restando ridimensionabile). Verificato in
`window.rs:1002` che `WindowBounds::Maximized(_)` chiama `platform_window.zoom()` — la stessa richiesta
`xdg_toplevel::set_maximized()` già usata (e poi erroneamente rimossa) dal primo pulsante "Massimizza".
Passato a `Maximized`; la dimensione di ripristino ora è deliberatamente il 75% del display invece di
essere identica (bug della prima tornata: rendeva massimizzato/ripristinato indistinguibili). Icona e
tooltip del pulsante seguono `Window::is_maximized()`.

Secondo bug, indipendente: lo zoom (rotellina o scroll a due dita) faceva crescere l'immagine a partire
da un angolo in alto a sinistra fisso (`pan` non veniva mai ricalcolato quando cambiava `zoom`),
spostando visibilmente il centro dell'immagine in basso a destra a ogni zoom-in. Nuova `zoom_around_center`
(logica pura, testata) ricalcola `pan` così il centro dell'immagine resta fermo mentre le sue dimensioni
cambiano — stesso bug presente fin dal viewer originale di STEP 5, solo poco visibile prima che STEP 5.8
rendesse corretta la centratura di partenza.

## Correzione post-verifica dal vivo, terza tornata: centratura per-render, resize/move quando ripristinata

Due difetti residui dopo la seconda tornata. **Immagine non centrata in massimizzato, spostata verso
l'alto a sinistra**: causa reale — la stessa razza asincrona già isolata per il fullscreen si applica
anche a `Maximized` (`Window::zoom()` è comunque una richiesta `xdg_toplevel`, confermata dal compositor
in modo asincrono). Il flag `centered: bool` calcolava la centratura una volta sola al primo `render()`,
che poteva ancora vedere le dimensioni pre-massimizzazione. Risolto cambiando modello: `pan` non è più
una posizione assoluta cacheata, ma un **offset dal centro del viewport** (`pan_delta`, `(0,0)` = al
centro), ricalcolato da zero a ogni `render()` con `window.viewport_size()` letto in quel preciso
momento (`compute_pan`, logica pura, testata) — immune per costruzione a qualunque tempistica del
compositor, senza bisogno di indovinare "quando" la finestra si è assestata. Effetto collaterale utile:
`zoom_around_center` non serve più — con questo modello il centro dell'immagine è sempre
`centro_viewport + pan_delta`, indipendente dallo zoom, quindi zoomare tiene il centro fermo per
costruzione.

**Finestra non ridimensionabile né spostabile da ripristinata**: `window_decorations: Client` significa
che è l'app, non il compositor, a dover disegnare le zone attive di resize e un'area di trascinamento —
non veniva disegnato nulla. `gpui_component` ha già esattamente questo meccanismo
(`window_border()`, in `window_border.rs`) usato automaticamente da `Root` per la finestra principale;
qui usato direttamente come wrapper nel `render()` di `ImageViewer` invece di passare a `Root`, perché
`Root` cambierebbe il tipo della view radice della finestra da `ImageViewer` a `Root`, rompendo tutte le
chiamate `WindowHandle<ImageViewer>::update` del riciclo del singleton. Per lo spostamento: lo sfondo
scuro (l'unica "barra del titolo" di questa finestra senza bordi) ora chiama `Window::start_window_move()`
al mouse-down, stesso meccanismo — verificato leggendo `title_bar.rs` — usato da `gpui_component::TitleBar`
stessa; un trascinamento che parte invece sull'immagine chiama `cx.stop_propagation()` per restare panning
e non spostare la finestra (stesso pattern già in uso in `ui::chat` per non far partire la selezione
testo insieme al click su un'immagine).

## Correzione post-verifica dal vivo, quarta tornata: regressione sui pulsanti, e una non-regressione

Rendere trascinabile *tutto* lo sfondo (terza tornata) era una regressione reale: i pulsanti minimizza/
massimizza/chiudi vi erano posizionati sopra (`absolute().top_4().right_4()`), e `Window::start_window_move()`
cattura il puntatore per la gestione interattiva del compositor — il mouse-up che il pulsante si aspettava
per registrare il click non arrivava più. Area trascinabile ristretta a una striscia superiore
(`TOP_BAR_HEIGHT = px(56.)`, poco più alta dei pulsanti), affiancata alla riga dei pulsanti in un layout
flex invece di due `absolute()` separati — le due zone non possono più sovrapporsi per costruzione,
niente da verificare sull'ordine di stacking.

## Correzione post-verifica dal vivo, quinta tornata: `window_border` mente sulla dimensione da massimizzata

I pulsanti restavano non cliccabili, ma solo da finestra massimizzata (da ripristinata funzionavano già
dopo la quarta tornata). Causa reale, diversa dall'ipotesi iniziale: `window_border()`'s `resize_edge`
legge `Window::window_bounds().get_bounds()` per sapere quanto è grande la finestra — e per
`WindowBounds::Maximized(bounds)`, `get_bounds()` restituisce sempre `bounds`, che l'enum stesso
documenta come "the restore size of the window" (confermato leggendo `platform.rs`), **mai** la
dimensione reale a schermo intero. Da massimizzata quella dimensione è quella scelta nella seconda
tornata per il ripristino (75% del display) — più piccola dello schermo vero. `resize_edge` confronta
la posizione del click con quella dimensione sbagliata (più piccola): un click vicino al bordo *reale*
dello schermo (dove stanno i pulsanti in alto a destra) risultava "oltre" la larghezza/altezza
riportata, letto come tentativo di ridimensionare, e faceva scattare `start_window_resize()` — stesso
meccanismo di cattura del puntatore già visto con `start_window_move()` nella quarta tornata, stavolta
innescato da `gpui_component` stesso, non da codice nostro.

Fix: `window_border()` avvolge il contenuto solo quando `!window.is_maximized()`. Ridimensionare
trascinando i bordi non ha comunque senso da massimizzata (ogni sistema operativo richiede prima di
ripristinare), quindi saltare il wrapper in quello stato non toglie nulla di reale.

Anche segnalato: alla chiusura del viewer compare `ERROR : window not found` nel log. **Non è un bug di
`rumble`** — verificato nel sorgente di `gpui` (`gpui_util-0.2.2/src/util.rs`'s `ResultExt::log_err`,
livello `Error`; il target vuoto viene da come quella funzione deriva il target dal percorso del file
sorgente cercando `"crates/"`, assente nel path di un pacchetto scaricato da crates.io). Origine esatta:
il callback `on_request_frame` che `Window::new` registra internamente (`window.rs:1017-1052`) — se il
compositor richiede un frame per una finestra proprio mentre sta venendo rimossa, il tentativo interno
di aggiornarla fallisce e viene loggato, ma gestito correttamente (nessun crash, nessuna perdita di
stato). Non prevenibile da `rumble` (interno alle closure di `Window::new`); visibile nel nostro output
solo perché `tracing-subscriber` 0.3 abilita di default il bridge verso il crate `log`.

## Test

8 nuovi test, stato finale (166 → 174): `ImageMime::extension()` (1), `reuse_action` — stessa immagine/
immagine diversa/solo bytes diversi (3), `compute_pan` — centratura a delta zero, delta applicato sopra
il centro, delta invariato al variare dello zoom, overflow simmetrico per immagine più grande del
viewport (4). Le funzioni intermedie `centered_pan`/`zoom_around_center` delle prime due tornate sono
state sostituite da `compute_pan` nella terza, non sommate. Chrome finestra reale (resize/move/
massimizza), clipboard e dialog di salvataggio non testabili automaticamente (hardware/OS, stessa
esenzione di `SoundEngine`/`cpal`) — verificati con build reale nel devcontainer
(`cargo build`, binario confermato su disco) più i test esistenti del pacchetto, nessun nuovo warning
clippy (resta solo il preesistente `enum_variant_names` su `chat/model.rs:27`).
