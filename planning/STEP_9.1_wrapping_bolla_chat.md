# STEP 9.1 — Wrapping del testo nelle bolle di chat, cap di larghezza relativo al pannello

Aperto da una segnalazione diretta dell'utente con screenshot (messaggio del bot "Mello" con una lista
`!help` molto lunga): le liste — e più in generale qualunque riga di testo lunga senza `<br/>` — sforavano
il bordo visibile della bolla invece di andare a capo. Sessione `/grill-me` per definire scope e
comportamento desiderato prima di intervenire.

## Decisioni prese in grilling

- **Scope generale**, non solo liste: il fix copre paragrafi, header, blockquote, liste — qualunque
  contenuto della bolla — non solo `Block::List`.
- **Token senza spazi**: nessun lavoro extra necessario — il `LineWrapper` di `gpui`
  (`text_system/line_wrapper.rs`) spezza già a metà parola quando non c'è uno spazio disponibile prima
  del limite di riga; basta che il `wrap_width` corretto raggiunga il testo.
- **Cap di larghezza relativo, non fisso** (cambiato a metà STEP su richiesta esplicita dell'utente): la
  bolla si espande **fino al 50%** della larghezza del pannello chat, non fino a un valore fisso in
  pixel (`max_w(px(560.0))` → `max_w_1_2()`, l'helper generato da `gpui` per `max-width: 50%`,
  `relative(0.5)`). "Fino a" è la parola chiave — non è una dimensione fissa, un messaggio corto resta
  piccolo.
- **Tracciamento**: micro-STEP dedicato (questo file), non solo un commit senza riepilogo — coerente con
  la convenzione del progetto.

## Diagnosi reale, in due tentativi falliti prima di quello corretto

**Primo tentativo (sbagliato, causa reale non verificata dal vivo)**: lettura del sorgente vendorizzato
di `gpui`/`gpui-component` (`crates/ui/src/text/node.rs`, la stessa versione pinnata da `rumble`) aveva
mostrato che il proprio renderer di liste applica `min_w_0()`/`flex_1()` sia sulla riga marcatore+testo
sia sulla colonna di testo, per aggirare il floor di default di `gpui`/taffy `min-width: auto` sugli
elementi flex. Applicato lo stesso pattern **ovunque** in `chat.rs` (bolla, `render_document`, ogni
variante di `render_block`, ogni livello di `render_list`) senza verifica dal vivo prima di procedere.

**Bug reale introdotto da quel primo tentativo, trovato dall'utente dal vivo**: ogni bolla collassava
alla larghezza minima possibile, indipendentemente dal contenuto — un messaggio di una sola parola e un
messaggio lunghissimo finivano identici. Causa: `min_w_0()` applicato anche ai livelli che sono
semplicemente `v_flex` di impilamento verticale (nessun `flex_1()`, nessuna percentuale), annidati dentro
il vero pannello ridimensionabile (`gpui_component::resizable`) che `main.rs` usa per roster/chat —
mai esercitato dal test iniziale (`ui::chat`'s own test costruiva `ChatView` isolata, senza
`h_resizable`). Rimuovere `min_w_0()` da quei livelli extra ha risolto il collasso ma **ha fatto
ricomparire il bug originale specificamente per le liste** (il `flex_1()` della colonna di testo, senza
`min_w_0()`, torna a rifiutarsi di restringersi sotto la larghezza naturale del contenuto).

**Causa reale, isolata bisecando con un test automatico** (non più per sola lettura di codice):
`min_w_0()` va messo **esclusivamente sull'elemento che porta `flex_1()`** (la colonna di testo dentro
la riga marcatore+testo di `render_list`), mai sulla riga `h_flex` che lo contiene né su alcun
contenitore di impilamento verticale attorno. Metterlo anche sulla riga, non solo sulla colonna, è
esattamente ciò che innescava il collasso quando il tutto è annidato dentro il pannello ridimensionabile
di `main.rs` (il cui stesso pannello chat ha già una combinazione `flex_grow_1()`/`flex_shrink_1()`/
`size_full()` senza `flex_basis` esplicito — non toccata, preesistente). Nessuna spiegazione teorica
completa del meccanismo esatto di taffy è stata raggiunta (irrilevante ai fini pratici): la diagnosi si è
fermata al bisecting empirico, confermato sia da un test di layout automatico sia dal vivo.

## Infrastruttura di test nuova: layout reale via `cx.debug_bounds`

Il primo giro di correzioni (min_w_0 ovunque) era passato pulito su `cargo test`/clippy/build eppure era
visibilmente rotto dal vivo — nessun test esistente leggeva mai una **dimensione di layout reale**, solo
struttura dati (`Document`/`Block`) o comportamento non geometrico. Aggiunto:

- `debug_selector` su `bubble` (`render_message`, id `"chat-bubble-{index}"`) e su `chat-log`
  (`ChatView::render`) — stesso meccanismo già usato per `"chat-input"` in `main.rs`, mai usato prima per
  leggere una *larghezza* invece che solo per un click simulato.
- `ui::chat::tests::bubble_width_grows_with_content_up_to_the_max_width_cap`: `ChatView` isolata (senza
  `h_resizable`), tre messaggi di lunghezza crescente, larghezze lette via `cx.debug_bounds` devono
  crescere in modo stretto e la più lunga deve fermarsi (non superare) il 50% del pannello.
- `main.rs`'s `full_window_long_list_message_bubble_is_wider_than_a_short_message`: **il test che ha
  davvero trovato il bug** — stessa identica gerarchia di `main()` (`RumbleWindow` con `h_resizable`
  roster/chat), un messaggio breve e una singola voce di lista lunga (stessa forma dello screenshot),
  verifica sia la larghezza (non collassata, non oltre il cap) sia l'**altezza** (deve essere
  sensibilmente maggiore di un messaggio a una riga — l'unico modo per distinguere "va a capo davvero"
  da "il box sembra abbastanza largo ma il testo sfora comunque su una riga sola", cosa che un controllo
  sulla sola larghezza non può distinguere).

Lezione registrata inline nei commenti di `render_list`/questi test: per bug di layout `gpui` puramente
geometrici, un test che resta a livello di `Document`/struttura dati o che esercita solo un widget in
isolamento (non l'intera gerarchia di finestra reale) può passare pulito e nascondere comunque una
regressione visibile solo dal vivo.

## Verifica dal vivo

Confermato dall'utente con lo stesso screenshot di partenza (`!help` del bot Mello): la lista va ora a
capo correttamente, la bolla si espande fino a circa metà del pannello invece di restare a larghezza
minima o sforare. Un bordo diagnostico temporaneo (rosso acceso, rimosso a fine STEP) è stato usato per
isolare "il box è stretto" da "il box è largo ma il testo non lo riempie" quando il colore di sfondo
della bolla si confondeva visivamente con lo sfondo della finestra nello screenshot.

**Nota di processo**: l'agente non ha accesso a strumenti di automazione GUI (niente `xdotool`/`wtype`) né
a uno screenshot funzionante in questo ambiente (X11 non raggiungibile dalla sandbox, Wayland/compositor
senza `wlr-screencopy`, portale GNOME che richiede conferma interattiva) — ogni verifica dal vivo in
questo STEP è passata per screenshot forniti dall'utente, non per iniziativa autonoma dell'agente.
**Correzione di processo esplicita durante questo STEP**: l'utente ha specificato di non voler più far
lanciare il binario dall'agente dentro il devcontainer (nessuna impostazione/certificato persistente
lì) — da qui in avanti il lancio per verifica dal vivo resta sempre a carico dell'utente.

## Codice toccato

- `crates/rumble/src/ui/chat.rs`: `render_message` (bolla: `max_w_1_2()` invece di `max_w(px(560.0))`,
  `debug_selector`), `render_list` (`min_w_0()` solo sulla colonna `flex_1()`), `render_system_message`
  (stesso principio, `min_w_0()` solo sull'unico elemento `flex_1()`), `render_block`'s `Block::CodeBlock`
  (deliberatamente non wrappato — monospazio/indentazione significativa, mai la stessa logica dei blocchi
  di testo — invece scroll orizzontale via `overflow_x_scroll()`, che richiede `.id(..)` da
  `StatefulInteractiveElement`), `ChatView::render` (`debug_selector` su `chat-log`).
- `crates/rumble/src/main.rs`: nuovo test `full_window_long_list_message_bubble_is_wider_than_a_short_message`.

## Copertura test

475 test totali (da 473 prima di questo STEP): 2 nuovi test di layout, `bubble_width_grows_with_content_up_to_the_max_width_cap`
in `ui::chat` (nato durante questo STEP, poi riscritto per il cap relativo) e
`full_window_long_list_message_bubble_is_wider_than_a_short_message` in `main.rs`. Clippy pulito
(solo il warning preesistente su `CodeBlock`). Build di debug e release entrambe pulite;
`target/debug/rumble` + `target/debug/run-with-certificate.sh` + `target/release/rumble` aggiornati a
fine STEP.
