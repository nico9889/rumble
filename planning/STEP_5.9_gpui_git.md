# STEP 5.9 — Migrazione a `gpui`/`gpui-component` versione `git`

## Contesto e trigger

`PLAN.md` aveva già registrato questo STEP durante STEP 5.8/5.9 come "pianificato, non ancora
iniziato", esplicitamente non bloccante per STEP 6b/6c. L'utente ha chiesto di verificare perché
sembrasse "saltato" prima di passare a STEP 6c — non lo era: era una decisione deliberata e
documentata. Una sessione di grilling dedicata (`/grilling`) ha stabilito l'intento reale (promuovere
lo STEP ora, prima di 6c, non contestare il rinvio originale) e alcune decisioni di scope:

- Pin esplicito (`rev = "<sha>"`) preferito a un semplice bump — poi rivelatosi impossibile in pratica
  (vedi sotto).
- Fase di ricerca API (sola lettura) **prima** di toccare `Cargo.toml`, per stimare la rottura reale.
- Verifica cross-piattaforma Windows/macOS: solo lettura sorgente, nessuna build/compile-check
  automatica (Windows sarebbe stato cross-compilabile via mingw, macOS no senza un Mac vero o un SDK
  Apple — l'utente ha scelto di non investire nemmeno nel primo).
- Costo del fetch git (repo `zed-industries/zed`, ~488 MB di storia) accettato come costo di sviluppo
  una tantum, in cache in `~/.cargo/git` dopo il primo fetch.

## Cosa NON ha causato questa migrazione (verificato di nuovo, non solo ripetuto da note precedenti)

- Il gap di clipboard immagini che ha motivato STEP 5.8: confermato ancora presente a `git` HEAD.
  `write_to_clipboard` non offre un mime immagine reale né su Wayland né su X11 in `gpui_linux`.
  `arboard` resta necessario, non un ripiego temporaneo.
- Il problema delle emoji (`text_system.rs`): riportato com'era, non riverificato di nuovo in questa
  sessione (già indagato a fondo in STEP 5.6b, e l'utente stesso lo aveva già confermato ancora presente
  su Zed Editor `git` HEAD).

## Cosa la migrazione ha effettivamente risolto (verificato nel sorgente, non assunto)

Lo zoom con gesture pinch del trackpad (nota aperta di STEP 5.8: assente in `0.2.2` su ogni backend) è
**ora supportato**: `gpui_linux` ha un binding reale a `zwp_pointer_gesture_pinch_v1` su Wayland
(gestione dell'evento pinch, `pinch_scale`) e un tracking dello scale su X11; `gpui_macos` ha il
selettore Cocoa `magnifyWithEvent:`. `rumble` non lo ricollega in questo STEP (fuori scope per un bump
di dipendenza puro — nessuna nuova funzionalità applicativa) ma la capacità upstream esiste, per uno
STEP futuro se il caso d'uso lo richiede.

## Fase 1 — Ricerca API (sola lettura, prima di ogni modifica a `Cargo.toml`)

Confrontato il sorgente vendorizzato di `gpui` `0.2.2`/`gpui-component` `0.5.1` (estratti in `/tmp`)
contro `git` HEAD di entrambi i repository, per ogni API che `rumble` usa davvero (non un'esplorazione
alla cieca): `Avatar`, `ListItem`, `ThemeColor`/`Theme`/`ActiveTheme`, `TitleBar`, `Root::new`,
`IconName` (ora generata da una macro `icon_named!` che legge la cartella icone al momento della
compilazione — variante `CircleUser` confermata ancora presente), `gpui_component_assets::Assets`,
`uniform_list` (stesso comportamento `layout_as_root` dello STEP 6b), `resizable::{h_resizable,
resizable_panel}`, `ThemeRegistry::watch_dir`, `Checkbox`, `Button` (icona ora tramite un tipo
`ButtonIcon` intermedio, ma con un blanket `From<Icon>` che rende trasparente ogni chiamata esistente),
`menu::ContextMenuExt` (bound irrobustito a richiedere anche `InteractiveElement`, già soddisfatto da
`Div`), `window_border()`, `WindowExt::open_dialog`, `InputState`/`InputEvent`/`Input`.

**Rotture reali trovate** (elenco completo — l'API si è rivelata sorprendentemente stabile nel
complesso, nonostante numerose aggiunte interne come i token per bottoni/grafici):

1. `InputEvent::PressEnter` guadagna un campo `shift: bool` (prima solo `{ secondary: bool }`) — il
   pattern in `ui/chat.rs` andava esteso con `..`. Nota collaterale: `gpui-component` `git` ha aggiunto
   un `submit_on_enter`/distinzione Shift nativa a `InputState::enter` — non adottata qui (fuori scope
   per un bump puro), ma potrebbe semplificare il workaround Shift+Enter di `rumble` in futuro.
2. `Dialog::confirm()` rimosso. Sostituito da `.button_props(DialogButtonProps::default()
   .show_cancel(true)).overlay_closable(false).close_button(false)` — esattamente l'implementazione
   che `confirm()` aveva in `0.5.1`, ora esposta a mano invece che come singolo metodo di comodo.
3. `Entity::update` su un handle forte non è più fallibile — in `0.2.2` restituiva `C::Result<R>` (un
   tipo associato su `AppContext`, `Result<R>` per `AsyncApp`, `R` diretto per contesti sincroni); a
   `git` HEAD restituisce sempre `R`. Tolto il wrapping `if let Ok(...)`/`.unwrap_or(...)`/`.is_err()`
   in diversi punti di `main.rs`. Un caso — il rilevamento "la finestra è stata chiusa" che faceva
   affidamento su questa fallibilità per interrompere il loop degli eventi — ha richiesto di catturare
   il `WindowHandle<Root>` restituito da `cx.open_window(...)` (prima scartato con `.unwrap()`) e usare
   `WindowHandle::update`, l'unica API rimasta fallibile apposta per questo caso ("fails if the window
   has been closed").
4. `ScrollHandle::max_offset()` da `Size<Pixels>` (campi `width`/`height`) a `Point<Pixels>` (campi
   `x`/`y`) — cambio di tipo più corretto semanticamente (un offset di scroll è una posizione, non una
   dimensione). `.height` → `.y` in due punti di `ui/chat.rs`.
5. `FocusHandle::focus()` guadagna un secondo argomento `cx: &mut App` (prima solo `window: &mut
   Window`). Due punti (`ui/chat.rs`, `ui/image_viewer.rs`), entrambi con `cx` già in scope.
6. `gpui::Application::new()` rimosso — costruire un `Application` ora richiede sempre un
   `Rc<dyn Platform>` esplicito. Sostituito con `gpui_platform::application()`, la funzione di comodo
   che monta upstream stesso usa nel proprio esempio di `gpui-component-assets`.

Nessuna rottura trovata (nonostante il refactor sostanziale attorno) in: `Avatar`, `ListItem`
(solo additivo), `ThemeColor`/`Theme` (via `Deref`, i campi piatti come `.secondary`/`.success` restano
identici; `.bg()` di `gpui` accetta ancora `Hsla` direttamente, i nuovi `ThemeToken` sono opzionali),
`TitleBar`, `Root::new`, `IconName::CircleUser`, `gpui_component_assets::Assets` (stesso percorso
pubblico, stessa impl di `AssetSource`), `uniform_list`, `resizable::*`, `ThemeRegistry::watch_dir`,
`Checkbox`, `Button` (icona), `ContextMenuExt`, `window_border()`, `WindowExt::open_dialog`.

## Fase 2 — Scelta dei pin

Coppia scelta: `gpui-component` al proprio `main` HEAD al momento (`bc174a7e...`) e `gpui` al commit
esatto che il **`Cargo.lock` di `gpui-component` stesso** pinnava per la propria dipendenza `gpui` a
quella revisione (`1a246efd...`) — cioè la combinazione che la CI di `gpui-component` costruisce
davvero, non una coppia indovinata in autonomia. Entrambi i commit verificati raggiungibili via API
GitHub prima di procedere.

**Il pin esplicito si è rivelato impossibile in pratica**, per due ragioni scoperte solo tentando (non
prevedibili dalla sola lettura dei manifest):

- Il manifest di `gpui-component` referenzia `gpui` (e transitivamente `gpui-component-assets`, tramite
  un riferimento `path` interno al proprio stesso checkout) senza alcun `rev` — un riferimento "bare"
  che fluttua sull'ultimo commit del branch di default al momento della risoluzione. Cargo non consulta
  mai il `Cargo.lock` committato *di una dipendenza*, solo il proprio manifest — quindi un nostro pin
  esplicito (`rev = "..."`) su `gpui` produceva due sorgenti distinte agli occhi di Cargo (la nostra,
  pinnata; quella di `gpui-component`, fluttuante) e quindi due copie incompatibili di `gpui` compilate
  insieme — un mismatch di tipo a runtime di compilazione, non un semplice warning. Lo stesso è successo
  per `gpui-component-assets` (conflitto sul valore `links`, che Cargo richiede unico nell'intero grafo).
- Il fix naturale, `[patch."https://github.com/zed-industries/zed"]` per forzare un `rev` specifico
  ovunque, è esso stesso bloccato da una limitazione documentata di Cargo: `[patch]` rifiuta di
  sostituire una sorgente git con un'altra sorgente che punta allo stesso URL di repository ("points to
  the same source, but patches must point to different sources") — indipendentemente dal `rev`
  specificato.

**Risoluzione pragmatica**: nessuno dei tre (`gpui`, `gpui-component`, `gpui-component-assets`) porta un
`rev =` esplicito in `Cargo.toml` — sono dichiarati "bare" (`git = "..."` senza altro), lasciando Cargo
unificarli naturalmente (stessa sorgente, stesso riferimento "bare", una sola risoluzione). Il pin
reale, riproducibile, vive nel `Cargo.lock` committato — un `cargo build` normale non lo tocca mai;
serve un `cargo update -p <crate>` esplicito per farlo avanzare. L'unica perdita reale rispetto
all'intento originale: il commit pinnato non è più leggibile a colpo d'occhio da `Cargo.toml` da solo,
serve aprire `Cargo.lock`. Documentato con un commento esteso su ciascuna delle tre dipendenze.

## Fase 3 — Correzione degli errori di compilazione

Applicate le sei rotture trovate in Fase 1, più una scoperta solo a build (la ricerca API era stata
fatta contro il commit `gpui` scelto in Fase 2, ma un `git` "bare" senza `rev` risolve al *tip corrente*
del branch di default al momento della risoluzione — di alcuni giorni più avanti — quindi alcune API si
sono spostate ulteriormente nel frattempo; nessuna sorpresa concettualmente diversa dalle sei già
trovate, solo commit diverso). `cargo build --workspace` pulito dopo le correzioni.

## Fase 4 — Toolchain e ambiente

- Il `git` HEAD di `gpui` usa `std::hint::cold_path` (`profiler.rs`), stabilizzato solo in Rust
  `1.95.0` — il `Dockerfile` del devcontainer era pinnato a `1.93.1` (`error[E0658]: use of unstable
  library feature`). La versione richiesta coincide esattamente con `gpui`'s own `rust-toolchain.toml`
  (`channel = "1.95.0"`, canale stabile, non nightly). `Dockerfile` aggiornato a
  `rust:1.95.0-slim-bookworm`; il vecchio container/immagine cache andava rimosso esplicitamente
  (`devcontainer up` da solo riusa un'immagine cache anche dopo un cambio del `Dockerfile`).
- `clippy` non è incluso nell'immagine `rust:1.95.0-slim-bookworm` (lo era nella `1.93.1` precedente) —
  aggiunto `rustup component add clippy` esplicito nel `Dockerfile`.
- Un panic a runtime al primo avvio (`internal error: entered unreachable code: At least one of the
  "wayland" or "x11" features must be enabled on gpui_linux or gpui_platform`): `gpui_platform` (nuova
  dipendenza diretta, necessaria per `gpui_platform::application()`, il rimpiazzo di
  `Application::new()`) ha `default = []` — nessuno **nel grafo di dipendenze normale** (non-dev) le
  abilita per noi. `gpui` stesso le richiede solo come propria *dev-dependency* (per i propri test
  interni), che non si propaga a valle. Risolto richiedendo esplicitamente
  `features = ["wayland", "x11"]` sulla nostra dipendenza diretta.

## Fase 5 — Verifica

**Automatica**: `cargo build --workspace` pulito; `cargo test --workspace` — 214 test, tutti verdi,
invariati rispetto a prima della migrazione (nessuna nuova logica applicativa, solo un bump di
dipendenza + correzioni meccaniche di API); `cargo clippy --workspace --all-targets` — pulito a parte
l'unico warning preesistente e non toccato da questo diff (`chat::model::Block::CodeBlock`,
`enum_variant_names`, già accettato in una sessione precedente).

**Manuale, dal vivo**: `target/debug/rumble` via `run-with-certificate.sh` (variabili equivalenti)
contro il server di test reale, canale 1 — log pulito: TCP/TLS/handshake, join canale, ping voce UDP confermato,
nessun panic. L'utente ha confermato visivamente che l'interfaccia (roster, chat, indicatore "sta
parlando", incluso il `Dialog` di conferma link esterno riscritto in Fase 3) funziona correttamente.

**Verifica cross-piattaforma** (Windows/macOS, come da grilling): solo lettura sorgente, nessuna
build/compile-check automatica — dichiarato onestamente come non testabile in questo ambiente.
`gpui_windows` e `gpui_macos` esistono entrambi come backend completi e sostanziali al commit `gpui`
risolto (non stub) — `platform.rs`, `window.rs`, `keyboard.rs`, `display.rs`, `dispatcher.rs` per
entrambi. Confermato inoltre che né `gpui-component` né `rumble` referenziano i crate per-OS
direttamente: `gpui_platform` è il punto di dispatch interno (`target.'cfg(target_os = "...")'
.dependencies` nel proprio manifest), quindi lo split in tre crate non aggiunge voci al nostro
manifest — è complessità solo a monte. `rumble` stesso non ha alcun `#[cfg(target_os = ...)]` nel
proprio sorgente (verificato con una ricerca sull'intero crate) — nessuna assunzione Linux-only propria
da correggere.

## File modificati

- `Cargo.toml` (workspace root) — rimosso un blocco `[patch]` rivelatosi non funzionante (vedi Fase 2).
- `crates/rumble/Cargo.toml` — `gpui`/`gpui-component`/`gpui-component-assets` da crates.io pinnato a
  `git` non pinnato (commenti estesi sul perché); nuova dipendenza diretta `gpui_platform` con
  `features = ["wayland", "x11"]`.
- `.devcontainer/Dockerfile` — immagine base `1.93.1` → `1.95.0`; aggiunto `rustup component add
  clippy`.
- `crates/rumble/src/main.rs` — `Application::new()` → `gpui_platform::application()`; rimosso
  l'`import` di `Application` (non più referenziato); tolto il wrapping `Result` da diverse chiamate a
  `Entity::update`; catturato `WindowHandle<Root>` per il rilevamento "finestra chiusa"; `cargo clippy
  --fix` ha rimosso gli ormai ridondanti `let _ =` su chiamate che restituiscono `()`.
- `crates/rumble/src/ui/chat.rs` — pattern `InputEvent::PressEnter` esteso con `..`;
  `Dialog::confirm()` sostituito dall'equivalente esplicito; `.focus(window)` → `.focus(window, cx)`;
  `.max_offset().height` → `.max_offset().y` (due punti); nuovo import `DialogButtonProps`.
- `crates/rumble/src/ui/image_viewer.rs` — `.focus(window)` → `.focus(window, cx)`.
- `crates/rumble/src/chat/sanitize.rs` — un `if` collassato nel `match` esterno (fix automatico di
  `cargo clippy --fix`, non collegato alle rotture API di questa migrazione).

## Cosa non è stato fatto (fuori scope, dichiarato esplicitamente)

- Nessuna nuova funzionalità applicativa (zoom pinch, `submit_on_enter` nativo dell'input) — pura
  migrazione di dipendenza, non un STEP di feature.
- Nessuna build/compile-check automatica per Windows/macOS (deciso esplicitamente in grilling).
- Nessun aggiornamento di `librumble`/`mumble`/`libmumble` — non toccati, non serviva.
