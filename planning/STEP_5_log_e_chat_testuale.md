# STEP 5 — Log / chat testuale

Stato: **fatto**.

## Scoperta imprevista che ha cambiato il design: `gpui-component::TextView::html()` non è utilizzabile

`PLAN.md` assumeva di poter passare HTML sanitizzato a `gpui_component::text::html()` per il
rendering del log. Investigando l'implementazione reale (`gpui-component 0.5.1`, `src/text/`) prima
di scrivere il sanitizzatore, sono emersi tre limiti che la rendono inutilizzabile per questo STEP:

1. **Nessun supporto `data:` URI per `<img>`**: il pipeline `img()` di `gpui` risolve solo
   `http(s)://`/path locali; una `src="data:..."` innesca un tentativo di HTTP GET destinato a
   fallire. Le immagini sono però esplicitamente richieste come `data:` URI da `PLAN.md`.
2. **Nessun hook di click sulle immagini**: il parser HTML di `TextView` non imposta mai
   `ImageNode.link`, quindi non c'è modo di aprire un viewer al click.
3. **Nessun supporto `<span style="color">`**: solo marks predefiniti (bold/italic/strike/code/link),
   niente stili inline arbitrari.

Deciso con analisi autonoma (non serviva grilling: è una scelta di implementazione interna, non una
decisione di scope/UX visibile — stesso genere di giudizio già usato in STEP 4 per scartare il widget
`Tree` di `gpui-component`) di renderizzare l'AST sanitizzato direttamente con le primitive di
`gpui` (`StyledText`/`InteractiveText` per testo stilizzato/cliccabile, `img()` con
`gpui::Image::from_bytes` per immagini in memoria) invece di passare da `TextView::html()`. Questo
risolve tutti e tre i limiti senza fork di dipendenze, ed è anzi più fedele allo spec di `PLAN.md`
(colore supportato, click immagine supportato) di quanto lo sarebbe stato usare la libreria così
com'è.

Conseguenza sul sanitizzatore: l'allowlist di tag non è "qualunque cosa Qt rich-text supporta" (come
l'originale, che si appoggia a `QTextDocument::setHtml`) ma esplicita — `b`/`strong`, `i`/`em`,
`s`/`del`, `code`, `span[style=color]`, `a[href]`, `img[src]`, `br`, `h1`-`h6`, `blockquote`, `pre` —
scelta per coincidere esattamente con ciò che il motore Markdown di questo stesso STEP può produrre,
più `span`/`img` che arrivano solo da altri client. Tabelle/liste (che l'originale renderizzerebbe
comunque, essendo nel subset HTML4 di Qt) sono escluse: nessun client dell'ecosistema Mumble le
produce mai (il motore Markdown originale non le emette), quindi non è stato speso lavoro per
supportarle.

## Cosa è stato implementato

- **`chat::model`** (nuovo modulo, `crates/rumble/src/chat/model.rs`): AST `Document`/`Block`
  (`Paragraph`/`Header`/`Blockquote`/`CodeBlock`)/`Inline` (`Text`/`Link`/`Image`/`Break`),
  agnostico sia da HTML sia da `gpui` — sia `sanitize` (ricezione) sia `markdown`/`compose`
  (composizione, tramite HTML intermedio) producono questa struttura.
- **`chat::sanitize`**: porting di `Log::validHtml` (`mumble/src/mumble/Log.cpp`) su
  `Document` invece che su una stringa HTML ri-serializzata. Usa `scraper`/`html5ever` per un parsing
  robusto contro HTML non fidato (niente parsing regex fatto a mano su input di rete). Allowlist
  schemi link identica all'originale (`Log::allowedSchemes()`, incluso `rtmp`/`magnet` — mancanti
  nella prima bozza, trovati rileggendo il sorgente). Un link con schema non ammesso perde *tutta*
  la formattazione (non solo l'href), non solo il testo: replica il comportamento originale di reset
  dell'intero `QTextCharFormat` piatto per-carattere (scoperto scrivendo il test — la prima
  implementazione manteneva lo stile nested, comportamento diverso dall'originale). Immagini: solo
  `data:` base64, formato *sniffato dai byte decodificati* (non dal MIME dichiarato) via crate
  `image`, cap 8 MiB / 4096px per lato (l'originale limita invece l'area pixel *aggregata* del
  documento renderizzato a 2048×2048 — non traducibile 1:1 su un albero di widget non ancora
  layoutato; un cap per-immagine è il limite più utile qui). 20 test.
- **`chat::markdown`**: porting di `Markdown::markdownToHTML` (`mumble/src/mumble/Markdown.cpp`) —
  scansione a singolo passaggio con cursore, costrutti provati in ordine di priorità *ancorati
  esattamente alla posizione corrente* (stesso principio di `AnchorAtOffsetMatchOption` nell'originale,
  verificato leggendo il sorgente C++ riga per riga per le regex esatte, non fidandosi di un
  riassunto approssimativo di una ricerca precedente che si è rivelato sbagliato su un caso — vedi
  sotto). **Deviazione intenzionale registrata in `PLAN.md`**: un singolo newline diventa `<br/>`
  (l'originale richiede una riga vuota/doppio invio). I newline dentro un code block restano
  letterali (placeholder-shielded durante la scansione, ripristinati alla fine) — nessuna conversione
  a `<br/>`, dato che `ui::chat` renderizza `Block::CodeBlock` come testo preformattato, non HTML.
  13 test.
- **`chat::compose`**: porting del percorso "Ctrl+Invio" (plain text) — escape HTML, ogni newline
  singolo già `<br/>` (nessuna deviazione qui, l'originale fa lo stesso), ogni spazio `&nbsp;` per
  evitare che il renderer del destinatario collassi gli spazi multipli. 5 test.
- **`net::bridge`**: `NetEvent::TextMessage` (prima ignorato, ora inoltrato);
  `ConnectionCommand::SendTextMessage { channel_id, html }` +
  `NetworkBridge::send_text_message(channel_id, html)` — usa il metodo dedicato
  `Connection::send_text_message` già presente in `mumble-client` (non un `send_raw` costruito a
  mano, a differenza di `MoveToChannel`/mute/deaf). Solo targeting per canale: STEP 5 non ha UI per
  scegliere un destinatario diverso (nessun bullet di `PLAN.md` lo richiede), quindi niente enum
  `ChatTarget` con varianti mai costruite — rimosso dalla bozza iniziale.
- **`state::chat`**: `ChatLog`/`ChatMessage`/`MessageScope` — porting della precedenza
  `tree_id > channel_id > session` e della scelta suono `PrivateTextMessage` solo per messaggi privati
  puri, da `MainWindow::msgTextMessage` (`mumble/src/mumble/Messages.cpp`). Non portato:
  `pSrc->bLocalIgnore` (nessuna ignore list in rumble) e tutto il ramo TTS (STEP 14 di `PLAN.md`).
  `push_outgoing` registra l'eco locale dei messaggi inviati (il server non la rimanda al mittente).
  7 test.
- **`sound`**: `SoundEvent::TextMessage`/`PrivateTextMessage`, asset già presenti da STEP 1
  (`assets/sounds/{TextMessage,PrivateTextMessage}.ogg`).
- **`ui::chat`** (nuovo): `ChatView` — scrollback (`div().overflow_y_scroll()`, non virtualizzato:
  un messaggio ha altezza troppo variabile — testo corto vs. immagine — per `uniform_list`; da
  rivedere se una sessione lunga rendesse necessaria la virtualizzazione) + casella di composizione
  (`gpui-component::input::Input`/`InputState`, `multi_line(true)`). Invio: sottoscritto
  `InputEvent::PressEnter{secondary}` — Invio semplice → `markdown_to_html`, Ctrl+Invio (il binding
  `"secondary-enter"` di `gpui`) → `plain_to_html`. `InputState` in modalità multi-linea inserisce
  sempre un `\n` letterale *prima* di emettere l'evento (nessun hook pre-inserimento disponibile):
  gestito togliendo quell'unico newline dal testo prima di trattarlo come messaggio da inviare.
  Render dell'AST: righe di testo accorpate in `StyledText`/`InteractiveText` (click sui link tramite
  range), immagini come riga a sé (mai in overflow, larghezza max box) con click che apre
  `ui::image_viewer`.
- **`ui::image_viewer`** (nuovo): finestra separata, zoom con rotella del mouse (`on_scroll_wheel`),
  pan trascinando con il tasto sinistro (`on_mouse_down`/`on_mouse_move`/`on_mouse_up`) — fix
  intenzionale rispetto all'originale, che lascia le immagini in overflow nel log con reflow del
  testo circostante (vedi `PLAN.md`).
- **`main.rs`**: `RumbleWindow` ora affianca `RosterView` (larghezza fissa) e `ChatView` (flex 1).
  Il nome visualizzato per i messaggi propri è preso dal primo `UserState` per la propria sessione
  con un `name` valorizzato. **Scoperta durante il primo run reale**: i widget `gpui-component`
  (`Input`, almeno) si aspettano che la vista radice della finestra sia un `gpui_component::Root` —
  altrimenti panico (`root.rs:268`, `Root::read`/`update` chiamati internamente da qualche
  meccanismo di overlay). `RumbleWindow` non può più essere la entity radice: `Root::new(rumble_window,
  window, cx)` lo è, con `rumble_window` recuperato tramite un `Rc<RefCell<Option<Entity<...>>>>`
  popolato sincronamente dentro la callback di `open_window`.

## Deviazioni/limiti noti, dichiarati onestamente

- **Niente Maiusc+Invio per newline letterale**: `InputState` non distingue Maiusc+Invio da un Invio
  semplice con i binding di default (nessun binding dedicato "shift-enter" nella tastiera di
  `gpui-component`) — verificato empiricamente non essere praticabile senza approfondire la
  logica di dispatch dei tasti di `gpui`, fuori scope per questo STEP. Con la deviazione già in
  `PLAN.md` (newline singolo → `<br/>`), l'impatto pratico è comunque ridotto.
- **Link `clientid:`/`channelid:`**: accettati dal sanitizzatore (nell'allowlist, per non troncare
  messaggi di altri client), ma il click è un no-op — l'originale li gestisce internamente
  (seleziona utente/canale), una funzione legata al drag&drop *in composizione* che nessun bullet di
  STEP 5 richiede. Stesso per gli schemi esterni più esotici (`spotify:`, `steam:`, `irc:`, `gg:`,
  `xmpp:`, `skype:`, `rtmp:`, `magnet:`) — click no-op invece di indovinare un comportamento
  OS-handler non verificabile qui.
- **Nessun messaggio privato (1-a-1) dall'interfaccia**: la casella di composizione invia sempre al
  canale corrente dell'utente locale (`Roster::my_channel_id`). Nessun bullet di `PLAN.md` STEP 5
  richiede un target picker; la ricezione di messaggi privati funziona comunque (`MessageScope::
  Private`, suono e badge `[PM]` dedicati).
- **Nessuna virtualizzazione dello scrollback** (vedi sopra) — corretto ma non ottimizzato per
  sessioni molto lunghe.

## Copertura test

`cargo test --package rumble` (nel devcontainer): **116 test**, tutti passanti (45 nuovi di questo
STEP: 20 `chat::sanitize`, 13 `chat::markdown`, 5 `chat::compose`, 7 `state::chat`; più 2 nuovi in
`state::roster` per `my_channel_id`).

- **Bug reali trovati scrivendo i test** (non solo confermati dopo): il primo tentativo di
  `chat::sanitize` iterava `Html::parse_fragment(...).tree.root().children()` assumendo che fossero
  già i nodi di primo livello dell'input — in realtà `scraper`/`html5ever` avvolgono sempre il
  frammento in un `<html>` implicito (verificato stampando l'albero), quindi *ogni* test con
  header/blockquote/code block falliva (contenuto appiattito, struttura persa). Corretto scendendo
  in `<html>`/`<body>` prima di iterare. Un secondo bug: il link con schema non ammesso manteneva lo
  stile nested (es. `<b>` dentro `<a href="javascript:...">`) invece di azzerare tutta la
  formattazione come l'originale — trovato dal test dedicato, non ovvio dalla sola lettura del codice
  C++.
- **Riassunto di ricerca rivelatosi impreciso, corretto rileggendo il sorgente**: l'esempio
  illustrativo "`**bold *italic* text**` renderizza l'`*italic*` interno come testo letterale dentro
  un `<b>`" (da una ricerca preliminare) non corrisponde al comportamento reale della regex
  `\*\*([^*]+)\*\*` (che esclude `*` dal contenuto catturato, quindi **non trova nessun match** per
  quell'input — il bold non scatta affatto). Riletto `Markdown.cpp` direttamente riga per riga per
  tutte le regex esatte prima di scrivere il porting; il comportamento reale (testato in
  `nested_asterisks_inside_bold_dont_nest_but_still_parse_as_italic_spans`) è che il primo `*`
  orfano viene escapato singolarmente e il resto del testo fa match come due span `<i>` separati.
  Anche il trimming del code block (newline iniziali/whitespace finale rimossi prima di emettere
  `<pre>`) mancava nella prima bozza — trovato con lo stesso confronto riga-per-riga.
- **Non testato in automatico**: `ui::chat`/`ui::image_viewer` (rendering `gpui` reale, I/O
  mouse/tastiera) — per costruzione, esentati dalla convenzione di `PLAN.md`. `state::chat`/
  `chat::sanitize`/`chat::markdown`/`chat::compose` coprono tutta la logica non-UI di questo STEP.

`cargo clippy --package rumble --all-targets`: un solo warning stilistico
(`enum_variant_names` su `Block::CodeBlock`, nome coerente con gli altri varianti — lasciato).

`cargo build --package rumble`: binario linkato. Run reale nel devcontainer (`VK_ICD_FILENAMES=...
lvp_icd.x86_64.json` per il rough edge Vulkan/AMD già documentato): 10s senza rete (stato vuoto,
verifica che `gpui_component::Root` risolva il panico di avvio), poi 12s connesso al
server di test reale (username dedicato `rumble-step5-check`, anonimo, nessun messaggio inviato per
non essere invasivi su un server condiviso) — roster popolato, nessun crash/panic in nessuno dei due
run (solo i warning ALSA attesi, nessuna scheda audio nel devcontainer).

## Note aperte per gli STEP successivi

- Maiusc+Invio per newline letterale nella composizione (vedi "Deviazioni").
- Target picker per messaggi privati/di gruppo (destinatario diverso dal canale corrente).
- Virtualizzazione dello scrollback se una sessione lunga lo rendesse necessario.
- `clientid:`/`channelid:` come navigazione interna (seleziona utente/canale nel roster) invece di
  no-op — richiede la feature di drag&drop in composizione che li genera, non presente.

## Fix post-STEP 5: `PermissionDenied` invisibile (bug reale, sessione successiva)

L'utente ha riportato "i messaggi vengono ricevuti, ma non inviati" subito dopo il completamento di
questo STEP. Diagnosi con la skill `diagnosing-bugs`, in ordine:

1. **Test unitario** (`net::bridge::tests::connection_command_send_text_message_is_sent_as_a_text_message`,
   pattern fake-server già usato per `MoveToChannel`): `ConnectionCommand::SendTextMessage` produce il
   `TextMessage` corretto sul wire — verde al primo run.
2. **Test di integrazione headless** (`ui::chat::tests::pressing_enter_sends_the_composed_message`,
   `tests::full_window_pressing_enter_sends_the_composed_message` in `main.rs`): dispatch *reale* di
   `gpui` via `TestAppContext`/`VisualTestContext` (`simulate_click`/`simulate_input`/
   `simulate_keystrokes`, non chiamando l'handler direttamente) attraverso il layout di produzione
   completo (`RosterView` + `ChatView`, non `ChatView` isolato) — richiesto scoprire
   `StatefulInteractiveElement::debug_selector` (distinto da `.id(...)`, necessario perché
   `VisualTestContext::debug_bounds` trovi le coordinate reali dell'elemento per un click simulato
   credibile). Verde anche questo, una volta risolto un errore di fixture iniziale (uno UserState di
   test senza `name` innescava la guardia "ignora sessione nuova senza nome" di
   `Roster::apply_user_state`, non un bug applicativo — confermato leggendo una cattura reale
   dell'handshake prodotta dal client di riferimento `pymumble-typed`, che mostra il proprio UserState nel burst
   iniziale **con** nome).
3. **Verifica live**: con un token di accesso e poi un certificato registrato (identità di test
   `TestBot`, copiata temporaneamente in una cartella locale non versionata, perché il devcontainer
   monta solo la cartella padre dei repository) contro un server di test Mumble 1.5 reale — invio reale di un `TextMessage` senza errori/disconnessione.

Tutti e tre i livelli hanno confermato che il *percorso di invio* è corretto. La domanda diretta
all'utente ("cosa succede esattamente?") ha isolato la causa reale: **"il messaggio appare nel mio
log ma non arriva agli altri"** — cioè l'eco locale (`ChatLog::push_outgoing`, ottimistico, esattamente
come nel client originale) mostra il messaggio *indipendentemente* da cosa risponde il server. Se il
server nega l'invio (tipicamente `PermissionDenied` per mancanza del permesso `TextMessage` in quel
canale — comune su hub pubblici con chat ristretta), rumble non mostrava **nulla**: nessun messaggio
di sistema nel log, solo un suono (`SoundEvent::PermissionDenied`, silenzioso senza scheda audio,
come nel devcontainer). L'originale instrada `PermissionDenied` nello stesso widget Log dei messaggi
di chat (`MainWindow::msgPermissionDenied`, `mumble/src/mumble/Messages.cpp`) — rumble non lo faceva.

**Fix**: `state::chat::ChatLog::push_system_message` (nuovo — messaggio senza mittente, corsivo,
`MessageScope::Unscoped`) + `state::chat::format_permission_denied` (porting del `switch` originale,
i rami che richiedono lookup Channel/ACL o utente per session id — `Permission`, `MissingCertificate`
— restano sul ramo `default`/`reason` come fa l'originale per ogni `DenyType` non gestito
esplicitamente; `H9K`, un easter egg, non portato). `main.rs` chiama entrambi su
`NetEvent::PermissionDenied`, oltre al suono già esistente.

**Lezione**: l'eco ottimistica lato client (fedele all'originale) richiede *sempre* un canale di
feedback visibile per il caso di rifiuto server-side — altrimenti un invio fallito è indistinguibile
da uno riuscito. Vale in generale per qualunque azione futura con eco ottimistica (STEP 9+ potrebbe
aggiungerne altre).
