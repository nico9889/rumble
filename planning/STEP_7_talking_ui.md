# STEP 7 — Talking UI

Finestra minimale always-on-top: solo canale corrente + stato "chi parla" degli utenti al suo
interno (PLAN.md). Aperto da una richiesta diretta dell'utente (non da `/grill-me`, ma con diverse
domande di chiarimento fatte lungo il percorso — vedi sotto): la Talking UI dev'essere disattivabile
su richiesta come nell'originale, tramite un menu con le stesse shortcut di Mumble, e l'impostazione
dev'essere persistita.

## Cosa è stato fatto

**Contenuto della finestra — chiarito con l'utente prima di scrivere codice**, perché PLAN.md non
specifica quale delle due liste possibili (l'originale distingue "utenti nel canale" da "utenti che
stanno effettivamente parlando ora"): un utente compare nella Talking UI **solo mentre sta
trasmettendo voce** (`User::talking`, STEP 6b), sparendo quando smette — stesso comportamento
"decluttering" dell'originale (`TalkingUI::on_talkingStateChanged`,
`mumble/src/mumble/TalkingUI.cpp`), deliberatamente senza l'opzione
`Settings::bTalkingUI_LocalUserStaysVisible` (un secondo setting persistito che l'utente non ha
chiesto qui). `ui::talking_ui::talking_users_in_channel` è la funzione pura testata (filtra per
canale + `talking`, ordina per nome); il resto del rendering riusa gli stessi mattoncini di
`ui::roster` (`Avatar`, icone mute/deafen) — entrambi i moduli ora condividono
`ui::decode_avatar`/`ui::user_status_icon_path`, prima privati a `ui::roster` (piccola dedup fatta
insieme allo STEP, non un giro `/simplify` separato).

**Persistenza — prima volta in `rumble`**: nuovo `state::settings::SettingsStore` (TOML,
`directories::ProjectDirs` con lo stesso identificatore `("info.mumble", "rumble", "rumble")` già
usato da `identity::IdentityStore`, ma sotto `config_dir()` invece di `data_dir()`), un solo campo
(`show_talking_ui`) — PLAN.md's STEP 9 è previsto crescere questo in una vera superficie di
impostazioni, questo STEP resta minimo per quanto serve qui. `serde`/`toml` promossi da dipendenze
transitive a dirette (`toml 0.8.23` arriva già via `rust-i18n-support`, usata internamente da
`gpui-component`) — zero nuovi crate nel grafo di build, stesso precedente di `rtrb` in STEP 6b.

**Menu applicativo — nuovo in `rumble`, prima non esisteva**: `ui::app_menu`, un solo menu
("Impostazioni") con una sola voce ("Talking UI", checkable). Deliberatamente non replica il resto
del menu "Impostazioni" originale (procedura guidata audio/certificato, interfaccia minima, filtro
canale, sintesi vocale) — appartengono a STEP che non esistono ancora (8/9/post-v1), aggiungere voci
disabilitate ora sarebbe UI speculativa a metà, contro le convenzioni del progetto.
`gpui::App::set_menus` **non renderizza nulla su Linux** (verificato in
`gpui_linux::linux::platform::LinuxPlatform::set_menus`: memorizza soltanto i dati, nessuna
integrazione con un menu globale GNOME) — `gpui_component::menu::AppMenuBar` è il fallback in-finestra
della libreria per questo esatto caso ("for Windows and Linux", commento proprio del sorgente),
renderizzato come figlio della `TitleBar` della finestra principale. **Shortcut**: la voce
`qaTalkingUIToggle` dell'originale non porta alcuna shortcut locale (`MainWindow.ui`), solo uno slot
di *shortcut globale* (`gsToggleTalkingUI`) senza combinazione di tasti di default — "copia le stesse
shortcut di Mumble" si traduce quindi in: nessuna shortcut su questa voce, esattamente come a monte.

**Finestra — `WindowKind`, due round, entrambi guidati da verifica dal vivo, non da una scelta
teorica azzeccata al primo colpo.** Prima scelta: `WindowKind::PopUp`, dopo aver letto il sorgente di
tutti e quattro i backend — reale always-on-top su macOS (`NSPopUpWindowLevel`) e Windows
(`WS_EX_TOPMOST`), verificati solo da sorgente (nessun Mac/Windows in questo ambiente); su X11
diventa `override_redirect` + tipo "notification". **Su Wayland non faceva nulla di speciale** —
confermato leggendo `WaylandSurfaceState::new`: `PopUp` cadeva nel ramo "tutti gli altri `WindowKind`
producono una xdg surface ordinaria", nessun parent, nessun hint di stacking — e dal vivo la finestra
non restava sopra **nemmeno alla finestra principale**. L'utente ha giustamente rifiutato "è un
limite noto di Wayland" come risposta finale finché restava sul tavolo un'alternativa più mirata:
**passato a `WindowKind::Floating`**, che sullo stesso backend Wayland (`WaylandClient::open_window`:
"Popups name their parent explicitly. Other kinds are parented to the focused window") chiama
`xdg_toplevel::set_parent` verso la finestra che ha il focus da tastiera al momento dell'apertura —
`set_parent` è una richiesta *core* di `xdg_shell`, non un'estensione wlr, quindi Mutter la rispetta
davvero. Risultato confermato dal vivo: la Talking UI ora resta sopra alla finestra principale di
`rumble` quando riattivata dal menu (la finestra principale ha sempre il focus in quel momento).
**Costo accettato**: il sorgente di `gpui_windows` mostra che `Floating` non porta `WS_EX_TOPMOST` su
Windows (lo aveva `PopUp`) — solo verificato da sorgente, mai testato dal vivo comunque. **Limite
residuo dichiarato**: il ripristino automatico all'avvio (`restore_startup_visibility`, chiamato
subito dopo l'apertura della finestra principale) può in teoria correre contro l'evento Wayland
asincrono di keyboard-focus della finestra principale appena creata — non risolvibile con un
"aspetta un po'" (lo stesso principio già fissato in STEP 5.8), `gpui` non espone un hook pubblico di
osservazione dell'attivazione finestra; lasciato come nota, il percorso interattivo (toggle dal menu)
non ne risente.

**Investigato fino in fondo, poi chiuso come limite di piattaforma permanente, non un bug da
rincorrere**: anche con `Floating`, la Talking UI non resta sopra alle finestre di *altre*
applicazioni su questo desktop (solo sopra alla finestra principale di `rumble` stessa) —
comportamento diverso dall'originale Qt, come segnalato dall'utente. Verificato con `wayland-info`
contro la sessione Mutter reale (non solo per sorgente/supposizione): `zwlr_layer_shell_v1` (l'unica
estensione Wayland che darebbe davvero stacking sopra-tutto) **non è tra i protocolli annunciati dal
compositor**. `xdg_shell` di per sé non ha alcuna richiesta "stai sopra a tutto"; anche passando al
backend X11 non aiuterebbe, dato che la tabella di atomi `_NET_WM_STATE` di `gpui`
(`gpui_linux::linux::x11::window`) non include `_NET_WM_STATE_ABOVE`. **L'utente ha verificato di
persona che il client Qt originale ha lo stesso identico limite su questa stessa sessione Wayland** —
conferma indipendente che non è uno scarto di `rumble`. Registrato come limite di piattaforma accettato
in via definitiva (vedi il commento dedicato in `ui::talking_ui`), non riaperto ogni volta che
riemerge.

## Quattro correzioni reali, tutte trovate dall'utente verificando dal vivo (non ipotizzate)

(la quarta, il cambio `PopUp` → `Floating`, è descritta sopra insieme al resto della sezione
"Finestra" — elencata qui solo per completezza del conteggio.)

**1. Nessuna decorazione/drag/chiusura sulla Talking UI.** Prima versione: `window_decorations`
lasciato al default, nessun bottone di chiusura, sul presupposto che fosse "solo un pannello di sola
lettura, si chiude dal menu". Segnalato dall'utente come lo stesso identico errore già fatto (e
corretto) in STEP 5.8 per `ui::image_viewer`. Corretto con lo stesso pattern già stabilito:
`window_decorations: Client`, `window_border()` per il resize, una striscia superiore trascinabile
(`Window::start_window_move()` su mouse-down) come sibling flex del pulsante di chiusura — mai
sovrapposti geometricamente, per non ripetere la regressione "sfondo intero trascinabile mangia il
click sui bottoni" già presa in STEP 5.8. Chiudere dalla X e disattivare dal menu ora convergono sullo
stesso stato persistito (`ui::app_menu`'s `on_close`, condiviso tra i due percorsi).

**2. Ordine delle label nella title bar della finestra principale.** Richiesta esplicita dell'utente
durante la verifica: "Rumble" come prima label, poi il menu "Impostazioni", poi il resto. `TitleBar`
di `gpui-component` avvolge i propri figli in una riga `justify_between` — due figli separati
(etichetta e menu) sarebbero finiti ai due estremi opposti; corretto raggruppandoli in un unico figlio
(`h_flex` con gap) così restano adiacenti all'inizio della riga.

**3. Chiudere la finestra principale non terminava l'app.** Bug reale, preesistente a questo STEP ma
mai notato prima: `QuitMode` di default di `gpui` (`LastWindowClosed` su Linux/Windows) termina
l'app solo quando **ogni** finestra è chiusa, non quando si chiude specificamente quella principale —
e né la Talking UI né `ui::image_viewer` sono mai stati "figli" (parent) della finestra principale
(nessun `WM_TRANSIENT_FOR`/`set_parent`, cablato da `gpui` solo per `WindowKind::Floating`/`Dialog`,
non `PopUp`/`Normal`). Segnalato dall'utente per la Talking UI; verificato che `ui::image_viewer` ha
esattamente lo stesso gap latente (semplicemente meno probabile da notare, un viewer di solito si
chiude ben prima della finestra principale). Corretto una sola volta, in `main.rs`, non window per
window: `cx.on_window_closed` confronta l'id della finestra appena chiusa con quello della finestra
principale e chiama `cx.quit()` se coincidono — copre automaticamente ogni finestra secondaria
presente e futura.

## Copertura test

8 nuovi test (231 → 239), clippy pulito (a parte l'unico warning preesistente su
`chat::model::Inline::CodeBlock`, non toccato):
- `state::settings`: default nascosto, file mancante/corrotto ricade sul default, un valore impostato
  sopravvive a un `SettingsStore` riaperto sullo stesso path, le directory padre mancanti vengono
  create al salvataggio.
- `ui::talking_ui::talking_users_in_channel`: solo gli utenti del canale giusto E che stanno parlando,
  ordinamento per nome, canale vuoto/sconosciuto produce lista vuota.

Nessuna logica pura da testare per `ui::app_menu` (wiring di azioni/menu, solo verificabile dal vivo)
né per la correzione del `TitleBar`/`on_window_closed` (puro comportamento a runtime di `gpui`).

## Verificato dal vivo (non solo per sorgente)

Build/test/clippy nel devcontainer; app lanciata dal vivo contro la sessione Wayland reale
dell'host (nessun tool di screenshot funzionante da dentro il container contro Mutter — sia `grim`
che `gnome-screenshot` falliscono per limiti del protocollo/D-Bus, non rilevante oltre questa nota)
— ogni verifica visiva è stata fatta direttamente dall'utente, non da schermate catturate da questa
sessione. Confermato dal vivo: menu visibile e funzionante, toggle apre/chiude la Talking UI, la
finestra è trascinabile e chiudibile con la X, chiudere la finestra principale termina tutto, la
persistenza sopravvive a un riavvio reale del processo (`show_talking_ui = true` scritto su disco,
riletto al lancio successivo, finestra riaperta automaticamente con la voce di menu già spuntata), e
la Talking UI resta sopra alla finestra principale di `rumble` dopo il passaggio a `Floating`. L'unico
comportamento **non** ottenuto, per nessuno dei due client (confermato dall'utente anche
sull'originale), è restare sopra alle finestre di *altre* applicazioni — limite di piattaforma
verificato empiricamente (non solo per sorgente) e accettato in via definitiva, vedi sopra.

## Note aperte per STEP futuri

- **Problema aperto, permanente, non di `rumble`**: la Talking UI non resta sopra alle finestre di
  altre applicazioni su Wayland/Mutter (solo sopra alla finestra principale di `rumble`) — condiviso
  con l'originale, verificato empiricamente non risolvibile da codice applicativo su questo
  compositor (nessun protocollo Wayland disponibile). Da riconsiderare solo se in futuro Mutter
  implementasse `wlr-layer-shell` o un protocollo equivalente standardizzato — nulla che `rumble`
  possa forzare da sé.
- **Posizione della finestra non persistita** (solo la visibilità) — l'originale salva
  `qpTalkingUI_Position` alla chiusura dell'app; `rumble` non ha ancora un hook "on app close"
  dedicato e l'utente non l'ha richiesto per questo STEP.
- **Nessun ridimensionamento automatico al contenuto** — dimensione fissa con scroll, per non
  riaprire la classe di bug di timing Wayland (`configure` asincrono) già presa e risolta in STEP 5.8
  per un'altra feature di dimensionamento dinamico.
- **`Settings::bTalkingUI_LocalUserStaysVisible`** (utente locale sempre visibile anche in silenzio)
  non implementato — deliberatamente, vedi sopra.
- Il resto della voce "Impostazioni" originale (procedura guidata audio/certificato, interfaccia
  minima, filtro canale, sintesi vocale) resta da aggiungere quando i rispettivi STEP (8/9/post-v1)
  atterrano — `ui::app_menu::build_menus` è già strutturato per crescere senza rework.
