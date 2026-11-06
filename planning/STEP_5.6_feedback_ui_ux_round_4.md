# STEP 5.6 — Quarto giro di feedback UI/UX (3 segnalazioni, via `/grill-me`)

Stato: **fatto** (2 su 3 implementate; la terza resta un'indagine aperta con diagnostica pronta).

Aperto da 3 segnalazioni dopo STEP 5.5, discusse con una sessione `/grill-me` prima di implementare —
ogni punto ambiguo confermato con l'utente prima di scrivere codice, non ipotizzato.

## 1. Immagini ed emoji ancora invisibili

L'utente ha fornito il messaggio HTML reale ricevuto (bot "Now playing", `<img
src="data:image/webp;base64,...">` **non** dentro un link — diverso dal caso di STEP 5.5 — più l'emoji
🎵 in un `<b>`). Prima di ipotizzare, verifica diretta: un test temporaneo in `chat::sanitize` ha fatto
passare quell'esatta stringa attraverso `sanitize()` — **decodifica perfettamente**: `Inline::Image`
con `mime: Webp`, 966 byte, 64×64, e l'emoji sopravvive intatta nel `TextRun`. Confermato anche fuori da
`rumble` (Pillow decodifica lo stesso WebP senza problemi). Il sanitizzatore non è la causa.

Chiesto all'utente (via `/grill-me`) se le icone SVG del roster (mic/volume/gruppo canali) sono
visibili: **sì**, solo le immagini raster e le emoji a colori non lo sono. Questo isola il problema alla
pipeline di composizione bitmap di `gpui` (percorso diverso da quello SVG — verificato leggendo
`platform.rs`: `ImageFormat::Svg` passa da `svg_renderer.render_pixmap`, gli altri formati da
`image::load_from_memory_with_format` + conversione RGBA→BGRA), non a un bug di logica in `rumble`.
Senza accesso a un display in questo ambiente, non è possibile andare oltre leggendo solo il codice.

**Deciso con l'utente**: aggiungere diagnostica e testare dal vivo, invece di continuare a ipotizzare.
`ui::chat::render_image` ora logga (`tracing::debug!`) mime/byte/dimensioni/altezza calcolata per ogni
immagine renderizzata — se compare quella riga con dati corretti ma l'immagine resta invisibile, il
problema è confermato lato `gpui`/GPU e non lato dati. `scripts/run-with-certificate.sh` documenta
anche il log di errore automatico di `gpui` stesso (`log::error!("Failed to load asset")`, già
instradato in `tracing`) da cercare nello stesso run.

**Non risolto in questo STEP** — resta una nota aperta in attesa di un run dal vivo con
`RUST_LOG=rumble=debug` e il relativo output.

## 2. Auto-scroll all'arrivo di un messaggio

Prima di implementare, chiarito con l'utente cosa intendeva esattamente per "scrolla il log dell'altezza
del messaggio": non uno scroll incondizionato (che avrebbe strappato la vista a chi legge cronologia più
in alto, contraddicendo la scelta esplicita di STEP 5.2), ma il comportamento standard delle chat —
resta agganciato al fondo se ci sei già, altrimenti nessun cambiamento.

`ChatView` guadagna `is_scrolled_to_bottom()` (fattorizzata dal calcolo già usato per la visibilità del
pulsante "scroll to bottom") e due nuovi metodi pubblici, `push_incoming`/`push_system_message`, che
avvolgono gli omonimi di `ChatLog` con il check "ero già in fondo?" prima e uno `scroll_to_bottom_now()`
dopo, se sì. `main.rs` ora chiama questi invece di `log_mut().push_*` direttamente — applicato in modo
uniforme a messaggi utente in arrivo **e** a messaggi di sistema (join/leave/kick/errori/...), non solo
ai primi, per coerenza (altrimenti un evento di sistema arrivato mentre si è in fondo avrebbe lasciato
l'utente "indietro di una riga" in modo incoerente rispetto a un messaggio normale).

## 3. Messaggi server "subtle"

Confermato con l'utente lo scope: si applica a **tutti** i messaggi di sistema (eventi roster, permessi
negati, errori di connessione — tutto ciò che passa per `push_system_message`), non solo agli eventi
roster introdotti in STEP 5.5.

`render_message` ora individua un messaggio di sistema (`sender_name.is_none()`) e delega a una nuova
funzione `render_system_message`: una singola riga inline — "HH:MM Server: testo" — colore attenuato
(`colors.muted_fg`) su timestamp, etichetta e testo, nessuna bolla. Il colore attenuato è applicato
esplicitamente sullo stile passato a `render_document` (non lasciato all'ereditarietà del
`.text_color()` del contenitore, che non tocca i `TextRun` già costruiti con un colore proprio).

## Copertura test

`cargo test --package rumble`: **164 test**, tutti passanti (nessuna nuova logica non-UI testabile in
questo giro — i tre cambiamenti sono tutti nel percorso di rendering `Render`/gpui, non testabile in
isolamento, coerente con la convenzione del progetto). `cargo clippy --package rumble --all-targets`:
nessun nuovo warning. `cargo build --package rumble`: pulito.

## Note aperte per gli step successivi

- Punto 1 (immagini/emoji invisibili) resta aperto — serve un run dal vivo con `RUST_LOG=rumble=debug`
  e il relativo output per proseguire l'indagine. Se il log "rendering chat image" compare con dati
  corretti ma l'immagine resta invisibile, il prossimo passo è probabilmente cercare problemi noti nel
  repository di `gpui` (bitmap/texture su questa combinazione di GPU/driver) piuttosto che continuare a
  cercare nel codice di `rumble`.
- Questo è ora il terzo problema di rendering bitmap/testo non confermato visivamente in questo progetto
  (icone invisibili di STEP 5.2, ora immagini+emoji) — se il pattern si ripete, vale la pena
  un'indagine strutturale dedicata invece di trattarli caso per caso.

## Pulizia post-hoc (`/simplify`, dopo STEP 5.6b) — round 1, solo il diff di STEP 5.6/5.6b

Prima passata di pulizia (non di correttezza), scope iniziale limitato al diff di STEP 5.6/5.6b — 4
agenti di review indipendenti (riuso, semplificazione, efficienza, altitudine) su `chat/sanitize.rs`,
`main.rs`, `ui/chat.rs`. Il plumbing `ServerConfig` di STEP 5.7 (`net/bridge.rs`, `state/mod.rs`) è
esplicitamente escluso — non ancora iniziato. **Scope corretto nel round 2 più sotto**: l'utente ha
chiarito che "verificare tutti gli step" significa tutto il codice generato finora, non solo l'ultimo
diff — vedi quella sezione per la passata su tutto `crates/rumble/src`.

**Applicato**:
- `ChatView::push_incoming`/`push_system_message` (introdotti in questo STEP) duplicavano lo stesso
  pattern "controlla `is_scrolled_to_bottom()`, delega, poi `scroll_to_bottom_now()` se sì" — estratto in
  un unico `follow_bottom(&mut self, f: impl FnOnce(&mut ChatLog) -> T) -> T` privato, i due metodi
  pubblici ora sono one-liner.
- `main.rs`: il campo `preview` del `tracing::debug!("incoming text message", ...)` (troncamento a 500
  caratteri del testo in arrivo) veniva costruito con un `let` prima della macro, quindi allocava ad ogni
  messaggio in arrivo anche con `rumble=debug` disattivato — spostato come espressione inline
  dell'argomento (`preview = %...`), dove il gate lazy di `tracing` lo salta quando il livello è spento.
- `ChatView::log_mut()` (mutable, bypassava il check "resta in fondo" appena introdotto) sostituito da
  `log()` a sola lettura — l'unico chiamante reale (`main.rs`'s test) legge solo `.messages.len()`,
  nessuna perdita di copertura.

**Segnalato ma non applicato** (fuori scope per una pulizia — cambierebbe comportamento o richiede
lavoro ben oltre questo STEP, non compiti da `/simplify`):
- Il fallback "riprova con `/` finale tolto" in `decode_data_image` (STEP 5.6b) risolve il sintomo per
  `src` di `<img>`, non la causa (html5ever che assorbe lo slash di self-closing in un attributo non
  quotato) — la stessa causa potrebbe ripresentarsi su `href` di `<a>`, senza un fix strutturale al layer
  di parsing HTML. Nota per un'eventuale futura occorrenza dello stesso sintomo altrove.
- `render_message` usa `message.sender_name.is_none()` come proxy per "è un messaggio di sistema": un
  messaggio utente reale il cui autore non è ancora risolto nel roster (es. prima che la sync iniziale
  sia completa) avrebbe `sender_name: None` allo stesso modo e verrebbe renderizzato come riga di sistema
  "Server:". Un fix più profondo (un campo/variante esplicito su `ChatMessage`) tocca il costruttore in
  `state/chat.rs` e i relativi test — non contenuto in una pulizia limitata al diff di questo STEP.
  **Aggiornamento round 2**: la stessa segnalazione è riemersa indipendentemente da 3 review su tutto il
  codice (non solo il diff), un segnale abbastanza forte da giustificare il fix — vedi il round 2 più
  sotto, ora risolto con un campo esplicito `ChatMessage::is_system`.
- La diagnostica `tracing::debug!("rendering chat image", ...)` in `render_image` (STEP 5.6, punto 1
  sopra) riemette gli stessi dati identici ad ogni ridisegno di `ChatView::render`, non solo quando
  un'immagine arriva/decodifica per la prima volta — lasciata invariata perché è esattamente la
  diagnostica temporanea in attesa del run dal vivo `RUST_LOG=rumble=debug` citato più sopra come nota
  aperta: toccarla ora rischierebbe di interferire con quella verifica ancora da fare.

**Verifica**: `cargo build`/`cargo test`/`cargo clippy --all-targets` eseguiti nel devcontainer
(`alsa-sys` richiede librerie di sistema assenti sull'host) — 166 test, tutti passanti, nessun nuovo
warning clippy (l'unico presente, `enum_variant_names` su `chat::model::Block::CodeBlock`, preesiste ed
è fuori da questo diff).

## Pulizia post-hoc (`/simplify`, dopo STEP 5.6b) — round 2, tutto il codice fino a STEP 5.6b

Su richiesta esplicita dell'utente ("verificare tutti gli step significa verificare tutto il codice
generato fin'ora"), stessa passata a 4 lenti ma su tutto `crates/rumble/src` (26 file, ~6900 righe,
STEP 1→5.6b), non solo l'ultimo diff. STEP 5.7 (`ServerConfig`) resta escluso come nel round 1, anche
se un arm-stub esiste già in `net/bridge.rs`/`state/mod.rs`/`main.rs`.

**Applicato**:
- Tabella `ImageMime ↔ image::ImageFormat/gpui::ImageFormat` duplicata **4 volte** (`chat/sanitize.rs`,
  `ui/chat.rs`, `ui/image_viewer.rs`, `ui/roster.rs::decode_avatar` — quest'ultimo bypassava del tutto
  `ImageMime`, andando diretto a `gpui::ImageFormat`) — segnalata indipendentemente da 3 delle 4 review.
  Consolidata in due punti: `ImageMime::from_image_format` (in `chat::model`, resta gpui-agnostic per
  design — vedi il modulo doc) e `ui::gpui_image_format` (nuovo, in `ui/mod.rs`, l'unico punto con una
  dipendenza `gpui` per questa conversione).
- Risoluzione "nome da roster" duplicata in `main.rs`/`ui/chat.rs`/`ui/roster.rs`, ognuna con un proprio
  `.get(&id).map(|x| x.name.clone())` e fallback diverso — `Roster` aveva già `user_name`/`channel_name`
  privati (con placeholder tipo "someone", pensati per i messaggi di sistema del sound-triage) ma nessun
  primitivo senza fallback da riusare altrove. Aggiunti `Roster::user_display_name`/`channel_display_name`
  pubblici (`Option<&str>`, nessun fallback), con `user_name`/`channel_name` ora costruiti sopra questi;
  i tre call site esterni li usano ora invece di re-implementare la lookup.
- `chat/sanitize.rs`: la mappa tag→stile (`b`/`i`/`s`/`code`/`span`) era scritta due volte, in
  `visit_inline` e `collect_text_runs` — estratta in `style_for_tag`, condivisa da entrambe.
- `main.rs`: coda quasi identica (~10 righe: estendi `sounds_to_play`, poi `push_system_message` per
  ogni evento) duplicata fra `NetEvent::UserState`/`NetEvent::UserRemove` — estratta in
  `apply_roster_events`.
- `chat/markdown.rs`: bold/italic/strikethrough/inline-code erano 4 blocchi copia-incolla "prova la
  regex, avvolgi in un tag, avanza il cursore" — estratti in `try_wrap`.
- `state/roster.rs`: `channel_order`/`user_order`, comparatori passati a `sort_by`, ricalcolavano
  `.to_lowercase()` a ogni confronto invece che una volta per elemento — convertiti in funzioni-chiave
  (`channel_order_key`/`user_order_key`) usate con `sort_by_cached_key`, che chiama la chiave una sola
  volta per elemento.
- `identity/store.rs`/`identity/mumble_compat.rs`: `TestDir` (temp dir di test, rimossa on-drop) era
  definita identica in entrambi i file — estratta in `identity::test_support` (nuovo modulo
  `#[cfg(test)]`), parametrizzata sul prefisso del nome directory.
- `ui/chat.rs`: `ChatView::render` clonava l'intero `Roster` (tutti i canali **e tutti gli utenti**,
  avatar compresi) a ogni render solo per il badge "(nome canale)" nell'intestazione di un messaggio —
  sostituito con uno snapshot leggero di sole `channel_id → nome` (`BTreeMap<u32, String>`), l'unica cosa
  che `render_message` legge davvero da quel parametro.
- `state/roster.rs`: `User::texture` era `Vec<u8>` — ogni `Roster::clone()` (compreso quello che
  `RosterView::render` fa a ogni frame per popolare `uniform_list`, che ha davvero bisogno dei dati
  utente completi, avatar incluso) copiava in profondità i byte dell'avatar di ogni utente online. Cambiato
  in `Arc<[u8]>` (stessa scelta già fatta per `chat::model::Image::bytes`) — un `Roster::clone()` ora
  incrementa un refcount invece di ricopiare i byte.
- `render_message` usava `sender_name.is_none()` come proxy di "è un messaggio di sistema" (vedi la nota
  del round 1 più sopra) — segnalato indipendentemente da tutte e 3 le review che lo controllavano
  (riuso implicito escluso), segnale abbastanza forte da giustificare il fix nonostante tocchi
  `state/chat.rs`. Aggiunto `ChatMessage::is_system: bool`, esplicito, settato `true` solo da
  `push_system_message`; `render_message` ora controlla quello invece di `sender_name.is_none()` — un
  messaggio reale il cui autore non è ancora noto al roster ora renderizza correttamente come messaggio
  normale, non più come riga "Server:".

**Segnalato ma non applicato** (richiederebbe un'architettura di caching/generalizzazione oltre lo scope
di una pulizia, o è troppo speculativo per agire senza un caso reale osservato):
- `ui/chat.rs::gpui_image_source`/`ui/roster.rs::decode_avatar` ridecodificano/ri-wrappano ogni immagine
  in un nuovo `Arc<gpui::Image>` a ogni render, non solo quando l'immagine arriva — richiederebbe una
  cache (es. il `gpui::Image` decodificato accanto ai byte grezzi) per evitare il lavoro ripetuto; non
  contenuto in una pulizia.
- L'ipotesi che lo stesso bug html5ever di STEP 5.6b (slash di self-closing assorbito in un attributo non
  quotato) possa ripresentarsi su `style="color:...''` di uno `<span>` non quotato è plausibile ma non
  osservata in un messaggio reale — nessuna azione finché non si presenta un caso concreto.
- Duplicazione minore, solo nei test: boilerplate di handshake ripetuto nei `#[tokio::test]` di
  `net/bridge.rs`, setup di finestra/roster ripetuto nei `#[gpui::test]` di `ui/chat.rs`, builder
  mute/deafen quasi identici in `ui/roster.rs`, blocchi di formattazione suono/messaggio quasi identici
  in `state/roster.rs`'s sound-triage (verbo diverso, stessa forma "You were X by {actor}" / "You X
  {name}" / "{name} X by {actor}") — segnalati dagli agenti ma lasciati: il guadagno è marginale e in
  almeno un caso (sound-triage) il rischio di alterare per errore un testo di messaggio già coperto da
  test esatti non vale il beneficio di leggibilità.

**Verifica**: stesso ciclo del round 1 (devcontainer, `alsa-sys` assente sull'host) dopo ogni gruppo di
modifiche — 166 test, tutti passanti, nessun nuovo warning clippy (stesso unico preesistente,
`enum_variant_names`).
