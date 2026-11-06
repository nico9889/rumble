# STEP 5.5 — Terzo giro di feedback UI/UX: 8 segnalazioni

Stato: **fatto**.

Aperto da una singola lista di 8 segnalazioni dell'utente su screenshot reali, di dimensione e natura
molto eterogenea (dettagli di padding fino a una feature nuova — selezione testo — e un bug reale nel
sanitizzatore HTML). Prima di implementare, tre indagini dedicate (agenti separati, letture dirette del
sorgente vendorizzato di `gpui`/`gpui-component`) hanno confermato le cause profonde di 3 dei problemi
riportati come "non funziona", invece di procedere per tentativi.

## 1. Padding a sinistra dei canali

Le righe del roster (`ui::roster::render_row`) avevano già `pl(indent)` per la gerarchia, ma lo sfondo
evidenziato di ogni riga (`ListItem`'s `.bg(...)`) iniziava letteralmente a x=0 — `ListItem` applica
padding solo al proprio *testo* interno (`px_3` fisso), non ai bordi della propria area cliccabile.
Fix: `.px_2()` sul contenitore `uniform_list` in `RosterView::render`.

## 2. Icona canale: cartella → gruppo

`gpui-component::IconName` non ha alcuna icona "persone/gruppo" (solo `Folder`/`FolderClosed`/
`FolderOpen` — verificato scorrendo l'intero enum). Vendorizzata `icons/rumble/users.svg` (Lucide,
stessa famiglia grafica delle icone mic/volume già vendorizzate in STEP 5.1), cablata in `ui::assets`
e usata al posto di `IconName::Folder` nelle righe canale.

## 3. Immagine mancante in un messaggio (bug reale, confermato)

Diagnosi confermata sia leggendo direttamente `chat::sanitize.rs` sia con un'indagine dedicata:
`collect_text_runs` (usata per il contenuto di un `<a>`) scarta silenziosamente qualunque `<img>`
annidato — il commento nel codice assumeva esplicitamente che "nessun client Mumble annida
link/immagini/a-capo dentro un link", un'assunzione reale ma sbagliata per bot che linkano la propria
miniatura al video sorgente (`<a href="https://...video"><img src="data:..."/></a>`). Qt (il client
originale) invece mantiene l'immagine cliccabile dentro l'anchor — verificato in `Log.cpp`:
`QTextDocument::setHtml` non scompone il contenuto di un anchor, e il solo post-processing che tocca i
link controlla lo schema, non la presenza di un'immagine.

Fix: `Inline::Image` guadagna un campo `link: Option<String>`; l'handler `<a>` in `sanitize.rs` rileva
ora il caso "link che avvolge una singola immagine" (`single_image_child`, tollerante a whitespace
attorno al tag) e produce `Inline::Image { link: Some(href), .. }` invece di degradare a link di solo
testo. `ui::chat::render_image`: se l'immagine porta un link, il click apre quel link (stesso dialog di
conferma di un link testuale) invece del visualizzatore zoom — comportamento equivalente a Qt, che
tratta l'immagine cliccabile esattamente come l'hyperlink che la avvolge. Caso misto
immagine+testo-reale nello stesso `<a>` resta non gestito (fallback al comportamento precedente,
immagine persa) — nessun messaggio reale osservato richiede quel caso. Bonus: il controllo `;base64`
in `decode_data_image` è ora case-insensitive.

5 nuovi test in `chat::sanitize::tests`.

## 4. Pulsante "scroll to bottom": visibilità + bug dei due click

Indagine dedicata su `gpui::ScrollHandle`/`Interactivity::clamp_scroll_position` (`div.rs`, letto
direttamente):
- **Visibilità**: ora nascosto quando il log non è scrollabile o è già in fondo, calcolato da
  `max_offset().height`/`offset().y` (`offset().y` diventa più negativo scorrendo verso il basso;
  "in fondo" è `offset().y ≈ -max_offset().height`).
- **Bug dei due click (reale, causa confermata)**: `scroll_to_bottom()` imposta solo un flag one-shot,
  consumato al prepaint *successivo* contro l'altezza del contenuto di *quel* frame — se un'immagine
  nel messaggio è ancora in decodifica (altezza quasi zero quel frame), il flag si consuma contro
  un'altezza più corta di quella reale, atterrando sopra il vero fondo; il bottone ricompare finché un
  frame con altezza assestata non riceve un secondo click. Fix: `scroll_to_bottom_now()` scrive
  direttamente un offset di overscroll enorme (`set_offset`) — il clamping di `gpui` lo ripristina
  sempre all'esatto fondo del frame *corrente*, qualunque altezza risulti quel frame, invece di fidarsi
  di un valore calcolato una volta e scartato. `window.refresh()` sostituito da `cx.notify()` (più
  economico, e comunque non era la causa del bug).

## 5. Doppio click sul canale non affidabile

Indagine dedicata sui backend Linux di `gpui` (`platform/linux/{wayland,x11}/client.rs`, letti
direttamente): il doppio click *è* implementato su entrambi i backend, ma il timer dei ~400ms usa
`Instant::now()` calcolato al momento in cui `gpui` processa l'evento (non il timestamp della
piattaforma), mentre ogni mouse-down forza un `window.refresh()` completo (`div.rs`) — sotto rendering
software (questo devcontainer) un frame lento tra i due click può far scadere la finestra e resettare
il contatore della piattaforma a 1, indistinguibile da un singolo click genuino dal lato di questa app.
Fix: `RosterView` non si fida più solo di `ClickEvent::click_count()` — tiene un proprio ultimo click
per canale (id + `Instant`) e considera doppio click un secondo click sullo stesso canale entro 400ms,
indipendentemente da cosa dice la piattaforma. Aggiunto `tracing::debug!` sul click e su
`NetworkBridge::move_to_channel` per diagnosticare dal vivo quale caso si verifica.

**Nota dall'utente durante l'indagine**: il problema potrebbe essere un falso positivo se l'utente di
test non ha permessi di spostamento — un rifiuto del server ora produce comunque un messaggio di sistema
in chat (fix STEP 5.4), quindi quello scenario è già coperto e distinguibile da un vero bug di click.

## 6. Testo dei messaggi selezionabile e copiabile

La scelta più impegnativa del gruppo: l'utente ha confermato di volere selezione reale via trascinamento
(non un semplice pulsante "copia"), dopo che l'indagine dedicata ha stabilito che la sola libreria di
`gpui-component` con selezione testo (`text::TextView`) non è riusabile — la sua macchina di selezione è
`pub(crate)`/`pub(super)` e non supporta `<span style="color">`, già usato dai messaggi in arrivo
(adottarla sarebbe una regressione).

Implementazione: nuovo elemento `gpui` personalizzato `SelectableTextRow` (sostituisce
`StyledText`/`InteractiveText` in ogni riga di testo, incluse le righe dei blocchi di codice), con:
- Stato di selezione condiviso (`SelectionState`, `Rc<RefCell<...>>`) tra tutte le righe del log.
- Algoritmo di geometria (`point_in_text_selection`, quali caratteri ricadono nel rettangolo di
  selezione; `paint_selection_highlight`, i quad evidenziati) portato — non riusato direttamente, non
  raggiungibile dall'esterno — da `gpui-component::text::inline` (letto dal sorgente vendorizzato),
  adattato per operare su una singola riga di testo invece che sul documento/AST di `TextView`.
- Click sui link: comportamento invariato (stesso dialog di conferma), ma ora verifica anche che non ci
  sia stato un trascinamento significativo (soglia 3px) prima di trattare un mouse-up come click.
- Copia: `Ctrl+C`/`Cmd+C` (contesto tastiera dedicato `"ChatLog"`, distinto da quello dell'`Input` di
  composizione) concatena il testo selezionato di ogni riga in ordine di documento e lo scrive negli
  appunti.
- Ogni elemento cliccabile del messaggio (link, immagine, nome mittente, badge canale) chiama
  `cx.stop_propagation()` per non far scattare anche l'avvio di una selezione sullo stesso click.

13 nuovi test (`point_in_text_selection`, soglia click-vs-trascinamento, bookkeeping della selezione per
riga). Non testabile in automatico: il rendering/trascinamento reale (richiede `Window`/layout di testo
veri) — dichiarato onestamente come nelle STEP precedenti.

## 7. Click su nome utente/canale nell'intestazione → selezione nel tree

`ChatMessage` guadagna `sender_session: Option<u32>` (letto da `TextMessage.actor`, già disponibile) e
`channel_id: Option<u32>` (da `TextMessage.channel_id`) — prima non tracciati affatto. Il nome del
mittente nell'intestazione del messaggio diventa cliccabile quando la sessione è nota (seleziona
l'utente nel tree); i messaggi con scope canale mostrano un piccolo badge "(nome canale)" cliccabile
(seleziona il canale) — mirror del comportamento dei link `clientid:`/`channelid:` dell'originale, ma
cablato direttamente (l'intestazione di `rumble` non passa dall'HTML sanitizzato). `RosterView` guadagna
un metodo pubblico `select(RowKind)`.

## 8. Eventi del server (join/leave/move/kick/ban/rename/mute/deafen/…) nel log

Il più esteso in termini di superficie: `state::roster::Roster` classificava già questi eventi in un
`SoundEvent` (porting delle stesse condizioni di `MainWindow::msgUserState`/`msgUserRemove`,
`Messages.cpp`) — mancava solo il testo. Nuovo tipo `RosterEvent { sound, message }`;
`apply_user_state_with_sounds`/`apply_user_remove_with_sounds` diventano
`apply_user_state_with_events`/`apply_user_remove_with_events`, estendendo gli stessi branch già
esistenti per costruire anche il messaggio (stesse condizioni che nell'originale emettono sia il suono
sia il log, quindi un secondo passaggio sull'albero di decisione sarebbe stato un duplicato). Copertura
completa rispetto a `Messages.cpp`: connessione/ingresso canale, spostamento canale (self e di terzi),
disconnessione, kick, ban, rename, self-mute/deafen, mute/deafen/suppress applicati da altri, priority
speaker, ascolto canali collegati. Escluso `Recording` (nessuna feature di registrazione in `rumble`).
`main.rs` inoltra sia il suono sia il messaggio (`push_system_message`) per ogni evento.

32 test di sound-triage esistenti rinominati/adattati (nessuna logica cambiata, solo il tipo restituito);
15 nuovi test dedicati al testo dei messaggi, uno per relazione/categoria principale.

## Copertura test

`cargo test --package rumble` (devcontainer): **164 test**, tutti passanti (da 140 a inizio STEP).
`cargo clippy --package rumble --all-targets`: nessun nuovo warning (resta il solo
`enum_variant_names` preesistente su `Block::CodeBlock`). `cargo build --package rumble`: pulito.

**Non verificato dal vivo**: nessuna delle 8 modifiche è stata osservata visivamente in questo
ambiente (nessun accesso a display/screenshot) — in particolare il rendering reale del trascinamento di
selezione (punto 6), il comportamento dei due click (punto 4/5) e l'aspetto dei badge cliccabili
nell'intestazione (punto 7) restano da confermare dall'utente con la build allegata. La logica di
business dietro ciascuno (geometria di selezione, soglie, classificazione eventi→testo, sanitizzazione
immagini) è invece coperta da test e verificata leggendo il sorgente delle librerie coinvolte, non per
tentativi.

## Note aperte per gli step successivi

- Caso "link con immagine + testo reale nello stesso `<a>`" (punto 3) non gestito — nessun messaggio
  reale osservato lo richiede; se emergesse, andrebbe esteso `single_image_child`/l'handler `<a>`.
- La selezione (punto 6) non supporta ancora lo scroll automatico trascinando oltre il bordo visibile
  del log — limite noto, accettabile per l'uso tipico.
- STEP 5.2's problema delle icone invisibili resta senza conferma visiva dall'utente — non toccato in
  questo STEP.
