# STEP 8.1 — Menu contestuali roster/canale/log

Stato: **fatto**.

Aperto da una domanda diretta dell'utente su un gap reale (nessun modo di ripulire la chat, kick/ban,
messaggio privato/a-canale) confermato non coperto da STEP 9 con un'analisi pedissequa di
`mumble/src/mumble/MainWindow.cpp` (client Qt originale, sola lettura) contro `rumble/crates/rumble/src/
ui/*.rs`, poi una sessione `/grill-me` completa prima di implementare (13 round di domande + risposte, più
2 domande aggiuntive emerse a metà implementazione — vedi sotto). Le decisioni di design sono registrate
nel paragrafo STEP 8.1 di `PLAN.md`; questo documento descrive l'attuazione.

## Confine di scope

Dentro questo STEP solo le azioni che richiedono un solo delta protobuf (pattern già stabilito
`ConnectionCommand` → `UserState`/`UserRemove`/`TextMessage` → `Connection::send_raw`) o solo stato
client-side, senza nuovi dialog complessi. Il resto (ACL editor, gestione struttura canali, Register,
Friend list, Comment/Avatar, User Information, `BanDialog` completo) resta STEP 11, ma compare già in
questo STEP come voce di menu disabilitata nella stessa posizione di Qt — evita di dover ritoccare la
struttura del menu a ogni pezzo di STEP 11 futuro.

## Cosa è stato implementato

### Rete (`net::bridge`)
`ConnectionCommand` cresce di 11 varianti — `KickUser`/`BanUser` (`UserRemove`), `MoveUserToChannel`/
`SetUserMute`/`SetUserDeaf`/`SetPrioritySpeaker` (`UserState` mirato a una sessione diversa da
`my_session`, a differenza di `MoveToChannel`/`SetSelfMute`/`SetSelfDeaf` esistenti), `ToggleChannelListening`
(`UserState.listening_channel_add/remove`, sempre su `my_session`), `SendPrivateMessage`/
`SendChannelMessage` (`TextMessage`, rispettivamente `session`/`tree_id` vs `channel_id`), `SetLocalMute`/
`SetLocalVolume` (nessun messaggio sul filo — stato locale in `drive_connection`, vedi sotto). Ognuna ha il
proprio metodo wrapper su `NetworkBridge` e un braccio nel match di `drive_connection`, verificato con un
test `tokio::io::duplex` dedicato per ogni forma di delta (14 test nuovi in `net::bridge`'s `mod tests`).
`librumble` non ha richiesto modifiche: `UserRemove`/`TextMessage` erano già decodificati/costruibili.

### Local Mute e Local Volume: muting/volume audio reali
Verificato leggendo `audio/mixer.rs`/`audio/jitter.rs` che il `Mixer` sommava indiscriminatamente ogni
speaker nel `JitterBuffer` — nessun filtro esistente. `JitterBuffer::render_into`/`Mixer::render` crescono
di due parametri (`muted: &HashSet<u32>`, `volumes: &HashMap<u32, f32>`), entrambi posseduti da
`drive_connection` (stesso thread che possiede già il `JitterBuffer` — **nessun `Arc<Mutex<>>` nuovo**,
coerente con la preferenza del progetto per canali/single-owner). Un locutore muto continua comunque a
essere drenato (la coda non si accumula, i suoi talk-spurt boundary continuano a funzionare) — solo la
somma finale nel mix viene saltata; il volume scala il campione prima della somma, e mute ha sempre
priorità su volume (mai moltiplicati insieme). Coperto da test dedicati in `audio::jitter`/`audio::mixer`.

**Nota**: il volume locale per-utente non era nello schema originale di `LocalUserPrefs` deciso in
grilling (solo `local_mute`/`local_ignore`/`local_ignore_tts`/`nickname`) — è emerso a metà
implementazione che "slider volume locale per-utente" era comunque nel testo del design ("inline nel
menu") senza che lo schema dati lo prevedesse. Aggiunto `local_volume: f32` (default `1.0`, per questo
`LocalUserPrefs` non deriva più `Default` ma ha un `impl Default` manuale).

### Stato locale per-utente (`state::Settings`)
`Settings::local_user_prefs: BTreeMap<String, LocalUserPrefs>`, chiave hash-certificato
(`state::roster::User::cert_hash`, nuovo campo popolato da `UserState.hash`), persistito nello stesso TOML
esistente con lo stesso pattern save-on-change di `favorites`. Una entry tutta-default viene rimossa
invece che tenuta (mai un file che accumula righe no-op). Un utente senza hash (anonimo) usa
`RosterView::session_only_prefs` — stato tenuto solo in sessione, mai persistito, coerente con
`logChangeNotPermanent` dell'originale.

`RosterView::reapply_local_prefs` risolve un problema reale: `drive_connection` resetta
`muted`/`volumes` a ogni riconnessione (i `session_id` non sono stabili tra connessioni diverse), mentre
le preferenze persistite sopravvivono. `main.rs` chiama `reapply_local_prefs` ogni volta che arriva uno
`UserState` con un campo `hash` — l'unico punto in cui questa sessione impara quale hash-certificato
corrisponde a quale sessione.

### Menu contestuale utente (`ui::roster_actions::user_menu`)
Join, Move Here (richiede permesso `Move`, verificato dal server — non tracciato localmente), Kick/Ban
(dialog con motivo opzionale, Ban è la versione semplificata: solo motivo, non il `BanDialog` completo con
IP/durata), Mute/Deafen server-side, Priority Speaker (voce con spunta), separatore, Local Mute/Local
Ignore (spunta, persistiti), Local Ignore TTS (**stub deliberato** anche se la TTS non esiste affatto
ancora — richiesta esplicita dell'utente in grilling, diverso dalle altre voci rimandate che almeno hanno
uno STEP target vicino), Local Volume... (dialog dedicato, vedi sotto), Local Nickname... (dialog con
input), Send Message... (messaggio privato). Tutto disabilitato quando il target è se stessi, tranne
Priority Speaker. Stub STEP 11: View Comment, Reset Avatar, User Information, Register, Friend
Add/Update/Remove.

### Menu contestuale canale (`ui::roster_actions::channel_menu`)
Join, Listen (spunta, `ToggleChannelListening`), Copy URL (`mumble:///<nome-encoded>?channel_id=<id>` —
niente host/porta/utente come nell'originale: non esiste un punto singolo con l'info di connessione live
raggiungibile da `RosterView` oggi), Send Message... (con checkbox "Include sub-channels" per l'invio
ricorsivo/`tree_id`), Hide/Pin (nuovo filtro/ordinamento client-side, vedi sotto). Stub STEP 11: Add
Channel, ACL..., Remove Channel, Link, Unlink, Unlink All.

**Hide/Pin**: `RosterView` guadagna `hidden_channels`/`pinned_channels: BTreeSet<u32>` (stato UI, come
`collapsed` — cancellati su `reset()`). `Roster::visible_rows` cresce di due parametri: un canale
nascosto salta la propria riga *e* tutto ciò che contiene (stesso comportamento ricorsivo di `collapsed`,
ma nasconde anche la riga del canale stesso, non solo il contenuto); un canale pin ordina prima dei
fratelli non-pin, altrimenti l'ordine normale posizione/nome è invariato.

### Menu contestuale log (`ui::chat`, sul contenitore `#chat-log`)
Copy, Select All (nuovo flag `select_all` su `SelectionState`, onorato da `range_in` indipendentemente da
un drag reale), separatore, Clear (`ChatLog::clear`, nessuna conferma — mirror esatto dell'originale, che
non chiede conferma nemmeno lui).

**Nota tecnica**: `ListItem` di `gpui-component` non implementa `InteractiveElement` nella revisione `git`
pinnata da questo progetto (a differenza della release crates.io, che ha un bound più permissivo su
`ContextMenuExt` — verificato leggendo entrambe le sorgenti), quindi `.context_menu(...)` non può essere
incatenato direttamente su un `ListItem`. Le righe roster avvolgono il `ListItem` in un `div()` che porta
il context menu, con il `ListItem` come unico figlio.

### Messaggi privati/a-canale-arbitrario
Riusano il motore di compose Markdown→HTML esistente (`chat::markdown_to_html`, STEP 5), non un input di
testo semplice. Appaiono inline nello stesso log principale (nessuna finestra/tab separata), con prefisso
cliccabile "To \<nome\>"/"From \<nome\>" (privati, distinti per direzione: un messaggio privato in uscita
mostra il destinatario tramite un nuovo campo `ChatMessage::target_session`, dato che il proprio
`sender_session` per un messaggio in uscita è la propria sessione, non quella del destinatario) o "To
#\<canale\>" (+" (Tree)" se ricorsivo, sostituendo il vecchio badge generico "(nome canale)"), stesso
meccanismo `clientid:`/`channelid:` di STEP 5.5 per selezionare nel tree.

`RosterView` guadagna `chat: Option<Entity<ChatView>>`, cablato subito dopo la costruzione di `ChatView`
in `main.rs` (`RosterView` esiste prima di `ChatView`, quindi non può essere un parametro del
costruttore) — necessario perché l'eco locale di un messaggio in uscita composto dal menu contestuale del
roster deve finire nel log, che `ChatView` possiede.

### Local Volume: uno slider vero, ma in un dialog proprio
Deciso in un secondo giro di `/grill-me` a metà implementazione, dopo aver trovato un vincolo tecnico:
`PopupMenuItem::element` (contenuto custom dentro una voce di menu) dismette il menu al primo click/
rilascio sull'intera riga (verificato leggendo `menu/popup_menu.rs`), quindi trascinare uno slider al suo
interno lo avrebbe interrotto a metà drag. Opzioni proposte: sottomenu con livelli preimpostati, popover
separato con slider vero, o stub rimandato a STEP 11. Scelta dell'utente: **popover separato con slider
vero** — realizzato come lo stesso meccanismo `AlertDialog` già usato per Kick/Ban/Nickname (non un
`gpui_component::Popover` vero e proprio, il cui modello trigger+content non si presta a essere aperto da
un click di un menu estraneo), con un `Slider`/`SliderState` di `gpui-component`. Applica il valore alla
chiusura ("Apply"), non live durante il drag — `SliderEvent::Change` richiederebbe una `Subscription` che
questo dialog one-shot non ha dove tenere viva, stesso pattern "leggi al conferma" già usato dagli altri
dialog di `ui::settings` per i propri `Input`.

## Bug trovato e corretto durante il lavoro (non nello scope originale di questo STEP)

Segnalato dall'utente a metà sessione: i link `<a href>` in chat erano cliccabili ma non si aprivano (né
appariva l'avviso di collegamento esterno), e non avevano alcuna decorazione visiva. Due cause reali,
entrambe in `ui::chat`:

1. **Il click non apriva mai il link**: `SelectableTextRow::paint` registrava il listener "questo
   mouse-up apre un link" solo dentro `else { }` di `if self.selection.is_dragging() { ... } else { ... }`.
   Il contenitore del log imposta `dragging = true` e richiede un repaint a *ogni* mouse-down sinistro,
   incluso uno che cade su un link — quel repaint arriva prima del mouse-up corrispondente, prende il
   ramo `if`, e non ri-registra mai il listener che sa aprire un link. Il dialog di avviso
   (`handle_link_click`) era corretto e raggiungibile, semplicemente non veniva mai chiamato. Il listener
   ora è registrato incondizionatamente; `SelectionState::is_click` (calcolato dalla posizione reale del
   mouse-up, non dallo stato di drag al momento del paint) distingue comunque correttamente un drag vero
   da un click.
2. **Nessuna decorazione**: il testo di `Inline::Link` passava per lo stesso `text_run_for` del testo
   normale, che applica solo bold/italic/colore/etc. *già presenti nell'HTML* — niente marcava "questo è
   un link". Ora colorato con il token tema `link` e sottolineato.

## Test coverage

380 → 401 test totali nel crate (dichiarato onestamente): coperti tutti i nuovi `ConnectionCommand` con
test `duplex` sul delta wire esatto, `JitterBuffer`/`Mixer` per mute/volume/priorità-mute-su-volume,
`Roster::visible_rows` per hide/pin, `SettingsStore`/`LocalUserPrefs` per persistenza e default,
`SelectionState` per select-all/clear, `ChatLog` per `clear`/`target_session`. **Non testato
automaticamente** (richiede interazione reale con una finestra gpui — stesso limite di ogni feature UI di
questo progetto): l'apertura/chiusura effettiva dei menu contestuali, i dialog (Kick/Ban/Nickname/Volume/
Send Message), lo slider trascinabile, e la sequenza di eventi mouse che ha causato il bug dei link — la
correttezza di questi è verificata leggendo il codice e la documentazione dei widget `gpui-component`
vendorizzati, non da un test automatico.

## Verifica dal vivo

Build/test/clippy puliti nel devcontainer. Avvio smoke-test del binario (senza GPU/audio reali disponibili
nell'ambiente di build, con fallback software `VK_ICD_FILENAMES`) confermato: nessun panic all'avvio.
**La verifica interattiva reale dei menu contestuali, dialog e slider resta da fare dal vivo dall'utente**
(nessun tool di controllo GUI disponibile in questa sessione per cliccare/trascinare autonomamente) —
stesso limite già presente per ogni STEP UI precedente di questo progetto.

## Note aperte esplicite per il futuro (da non perdere)

- **Sanitizzatore HTML in ricezione non supporta `<ul>/<ol>/<li>`**: verificato leggendo `Log::validHtml`
  che il client Qt non ha affatto un sanitizzatore ad allowlist di tag (usa un vero `QTextDocument`,
  controlla solo lo schema dei link e la dimensione). `chat::sanitize` di `rumble` ha un allowlist scritto
  a mano che non riconosce le liste. Né `Markdown.cpp` né `RichTextEditor` originali offrono un modo di
  *comporre* una lista, quindi il gap riguarda solo la ricezione. Annotato su richiesta esplicita
  dell'utente, non affrontato in questo STEP.
- **Nodo "Listener" nel tree** (rappresentazione dedicata dei canali in ascolto, con proprio menu/slider
  volume): questo STEP porta solo il toggle nel menu del canale (voce con spunta), nessun nodo/slider
  dedicato — richiede lavoro sul modello dati dell'albero, rimandato.
- **Kick/Ban con `BanDialog` completo**, **ACL editor**, **gestione struttura canali**, **Register**,
  **Friend list**, **Comment/Avatar**, **User Information** — deferiti a STEP 11, già presenti come stub
  disabilitati in questo STEP.
