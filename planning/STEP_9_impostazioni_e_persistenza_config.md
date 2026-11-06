# STEP 9 — Impostazioni & persistenza config

Stato: **fatto** (implementazione + test automatici + build/clippy puliti nel devcontainer; verifica
interattiva dal vivo — click-through reale del dialogo di conflitto scorciatoie, del selettore tema, del
dialogo di conferma uscita — ancora da fare dall'utente, vedi "Verifica dal vivo" in fondo).

Pianificato in una sessione `/grill-me` dedicata dopo la chiusura di STEP 8.3, un unico STEP. Copre
quattro aree: framework di scorciatoie locali, preferenze UI, robustezza configurazione corrotta,
formato/percorso config per-OS. **Deviazione dal piano originale**: la sessione di grilling aveva
concordato un commit separato per area invece di sotto-STEP numerati come 7.1-7.7 — in pratica
`state::settings`/`ui::settings` sono toccati da più aree contemporaneamente (i nuovi campi shortcuts,
tema/geometria/conferma-uscita, e il backup-corrotto convivono nello stesso file), e uno split per hunk
fatto a posteriori sull'intero diff avrebbe rischiato commit intermedi incoerenti per un beneficio reale
minimo (nessuno farà mai bisect tra "shortcuts" e "backup corrotto" dentro lo stesso STEP) — finito come
un commit unico e ben organizzato, stesso trattamento pragmatico già usato per STEP 8.3.

## A. Framework di scorciatoie locali, generale e unificato

Sostituisce interamente il singolo binding PTT di STEP 7.2. Nuovo `state::shortcuts::ShortcutAction`
(enum a variante fissa: `PushToTalk`, `MuteSelf`, `DeafenSelf`, `ToggleTalkingUi`, `ServerDisconnect`,
`OpenSettings`, `CycleTransmitMode`), ciascuna con un `TriggerKind` (`Hold` o `Press`) deciso dal codice,
non configurabile dall'utente — solo `PushToTalk` è `Hold`. `Settings::shortcuts:
BTreeMap<ShortcutAction, KeyCombo>` sostituisce `Settings::ptt_key`; **nessuna migrazione** dal vecchio
campo (decisione esplicita dell'utente: il progetto non è ancora rilasciato) — solo `PushToTalk → f8`
resta preimpostato, le altre azioni partono sbindate, stesso comportamento "nessun default"
dell'originale per `MuteSelf`/`DeafenSelf` (verificato: `MainWindow.cpp:240-247` le costruisce con uno
`0` finale).

`main.rs`'s `RumbleWindow::fire_shortcut`/`release_shortcut` sostituiscono la vecchia logica PTT-only in
`on_key_down`/`on_key_up`: ogni binding viene letto fresco da `SettingsStore` a ogni evento (come prima),
un'unica iterazione sulla mappa dispaccia all'azione che matcha. `ToggleTalkingUi`/`ServerDisconnect`/
`OpenSettings` riusano le action `gpui` già esistenti in `ui::app_menu` via `Window::dispatch_action`
invece di duplicare la logica dei loro `cx.on_action` — confermato leggendo `dispatch_action_on_node_inner`
(`gpui` pinned `1764c2f`) che controlla prima i listener globali registrati con `cx.on_action`, quindi
questo raggiunge esattamente lo stesso codice di un click sul menu.

**Soppressione totale durante digitazione**: nessuna scorciatoia (PTT incluso) scatta mentre il box di
composizione chat ha il focus da tastiera — nessuna eccezione per i modificatori. Decisione presa dopo
aver verificato che `InputState::on_key_down` (`gpui-component`, checkout pinnato `bc174a7`) non chiama
mai `stop_propagation`, quindi ogni tasto digitato in chat raggiungerebbe comunque il listener di
`RumbleWindow`; e dopo aver verificato che una validazione "questo tasto produce testo?" al momento della
cattura non è dimostrabile completa per ogni layout/IME (in particolare la composizione IME per CJK,
dove un singolo keystroke romaji non corrisponde necessariamente a un carattere inserito) leggendo solo
il sorgente. Implementato come *focus check*, non per-tasto: `ChatView::compose_is_focused`. Il **rilascio**
(key-up) non è invece soppresso — non innesca mai un nuovo effetto collaterale (solo `PushToTalk` fa
qualcosa lì, e solo ferma l'audio già in corso), sopprimerlo rischierebbe di lasciare il PTT bloccato
attivo se il focus si sposta sul box di composizione a metà pressione.

Pagina "Shortcuts": una riga `KeystrokeCapture` per azione (il widget era già pensato per questo riuso,
per un doc comment lasciato in STEP 7.2). Catturare una combinazione già assegnata a un'altra azione apre
un `AlertDialog` di conferma ("già usata da X — riassegnare?"); confermando, il vecchio binding viene
rimosso (un solo proprietario per combinazione, mai dispatch multiplo sulla stessa combo); annullando, la
riga torna a mostrare il valore precedente. `KeystrokeCapture::on_change` è stato esteso per ricevere
anche `&mut Window` (serve per aprire il dialogo) e ha guadagnato `set_value` (permette a un chiamante
esterno di correggere il valore visualizzato senza una vera cattura — usato sia per l'annullamento sia
per aggiornare la riga "perdente" dopo una riassegnazione confermata).

**Test**: `state::shortcuts` (trigger kind per azione, round-trip TOML come chiave di mappa, etichette
distinte), `state::settings` (default solo-PTT, binding/unbinding persistono), un test `#[gpui::test]`
in `main.rs` (`typing_in_the_compose_box_does_not_trigger_a_bound_shortcut`) che lega `MuteSelf` alla
lettera "h", digita "hello" nel box reale e verifica sia che il messaggio esca intatto sia che il
self-mute non scatti — regressione diretta sulla decisione di design più discussa di questo STEP.

## B. Preferenze UI

Nuova pagina "Appearance" in `ui::settings`: selettore di tema (dropdown "Follow system" + ogni tema
registrato in `ThemeRegistry`, i 22 built-in caricati da STEP 5.9) e "Confirm before quitting while
connected" (switch, default `true`). `ui::settings::apply_theme_preference` imposta *sia* `Theme::
light_theme` che `dark_theme` sullo stesso `ThemeConfig` scelto quando l'utente fissa un tema specifico
— questo fa sì che il successivo cambio automatico chiaro/scuro del sistema operativo (l'osservatore
`sync_system_appearance` di STEP 5.1, invariato) continui a riapplicare lo stesso tema fissato invece di
tornare silenziosamente ai default del registry.

Ricorda dimensione/posizione della finestra principale: `state::WindowGeometry` (campi `f32` semplici, non
`gpui::Bounds` direttamente), catturata una volta sola in `Window::on_window_should_close` (non a ogni
resize/move) e usata per calcolare i bound iniziali al prossimo avvio. Deliberatamente non ricorda anche
lo stato massimizzato/fullscreen (`WindowBounds::Maximized`/`Fullscreen` portano comunque le dimensioni
di *restore*, non quelle live — la stessa lezione di STEP 5.8 — quindi questa è già la scelta corretta,
non solo la più semplice).

Conferma uscita mentre connessi: `gpui` 0.2.2's `on_window_should_close` è sincrono (`Fn(&mut Window,
&mut App) -> bool`, nessuno spazio per un dialogo asincrono al suo interno) — il pattern usato è
annulla-e-riapri-via-dialogo: la callback ritorna `false` per fermare il tentativo di chiusura, apre un
`AlertDialog` di conferma come effetto collaterale, e il suo `on_ok` chiama `Window::remove_window()`
direttamente (una chiusura reale e incondizionata, non un altro giro di `on_should_close`) solo dopo
conferma. Semplificato dal "Quit behavior" a 5 stati dell'originale — gli altri stati dipendono dalla
tray icon, non presente in `rumble` (vedi `MISSING_FEATURES.md`).

**Always on top rimosso dallo scope**, deciso live con l'utente durante l'implementazione: `gpui` 0.2.2
non offre nessuna primitiva live-togglable per la finestra principale (`WindowKind::PopUp`/`Floating` si
impostano solo alla creazione della finestra, e `Floating` è comunque relativo a una finestra *parent*,
che la finestra principale non ha) — e su Wayland il protocollo `xdg-shell` non espone proprio il
concetto per una finestra top-level normale, non solo un gap di `gpui`. Loggato in `MISSING_FEATURES.md`
invece di spedire un toggle che non farebbe nulla.

**Esplicitamente non-goal** (non in `MISSING_FEATURES.md` — scelte architetturali già prese, non gap da
recuperare): le modalità di layout Hybrid/Custom/Stacked/Classic dell'originale (sostituite dai pannelli
ridimensionabili fissi di `gpui`, dalla STEP 4); il menu "Developer" (sostituito da `RUST_LOG`/
`tracing`); la stringa di separazione gerarchia canali e "mostra menu contestuale nella menu bar"
(dettagli cosmetici Qt-specifici).

**Test**: `state::window_geometry` (round-trip `gpui::Bounds` e TOML), `state::settings` (default e
persistenza dei tre nuovi campi).

## C. Robustezza configurazione corrotta

`SettingsStore::open`/`at`: se `settings.toml` esiste ma non fa il parsing (sintassi TOML invalida, o una
forma che `Settings` non accetta più), il file viene rinominato in `settings.toml.bck` (sovrascrivendo un
backup precedente — non si accumula uno storico, decisione esplicita dell'utente) prima di ripartire da
`Settings::default()`. Un file semplicemente assente (vero primo avvio) non genera nessun backup. **Nessun
recupero selettivo dei campi "fondamentali"** (es. `active_identity_path`, `favorites`) in questo STEP —
rimandato esplicitamente su richiesta dell'utente, non è un gap di parità con l'originale.

**Test**: `state::settings` (`a_corrupt_file_is_renamed_to_a_bck_backup`,
`a_second_corruption_overwrites_the_previous_backup`, `no_backup_is_created_for_a_missing_file`).

## D. Formato/percorso config per-OS

Nessuna domanda di design aperta: `directories::ProjectDirs` + TOML restano la scelta, cross-platform per
costruzione (già usati da `Settings`/`IdentityStore`/`FavoritesStore`). Verificato solo su Linux in questa
sessione (devcontainer) — resta da verificare dal vivo su Windows/macOS quando disponibile, non blocca la
chiusura dello STEP.

## MISSING_FEATURES.md

Nuove voci: sei feature senza alcuna funzionalità sottostante in `rumble` (volume di uscita globale,
ricerca in-app, whisper/shout, listen-to-channel, invio messaggi preimpostati, system tray/minimize-to-tray),
la personalizzazione aspetto della Talking UI, e always-on-top (infattibile con l'attuale `gpui`).

## Bug reale trovato dall'utente al primo avvio dal vivo: solo 2 temi invece di 22

Screenshot dell'utente: il dropdown della pagina Appearance mostrava solo "Follow system"/"Default
Light"/"Default Dark", non i 22 temi attesi. **Causa reale** (non un difetto della UI di STEP 9 in sé,
ma un bug preesistente da STEP 5.9 mai emerso finché niente elencava i temi): `main.rs` caricava i temi
con `gpui_component::ThemeRegistry::watch_dir`, che legge da un **percorso filesystem risolto a runtime**
a partire da `env!("CARGO_MANIFEST_DIR")` — una costante **a compile-time** incorporata nel binario. Il
binario era stato compilato dentro il devcontainer (workspace montato su `/workspace`), ma eseguito
sull'host reale, dove `/workspace` non esiste affatto — confermato con `strings target/debug/rumble |
grep assets/themes`, che mostra letteralmente `/workspace/rumble/crates/rumble` incorporato nel
binario. `ThemeRegistry` è quindi silenziosamente ricaduta sui soli 2 temi di default, senza errori
visibili all'utente. Ogni altro asset in questo progetto (icone, suoni, `ui::assets::Assets`) usa già
`include_bytes!`/`include_str!` — un percorso *relativo al file sorgente*, incorporato a compile-time,
corretto a prescindere da dove il binario viene poi eseguito — i temi erano l'unica eccezione a questa
convenzione. **Fix**: i 22 JSON dei temi sono ora incorporati con `include_str!`
(`ui::assets::BUILTIN_THEME_JSONS`) e caricati con `ThemeRegistry::load_themes_from_str`, niente più
`watch_dir`/percorso a runtime. Nuovo test di regressione
(`tests::every_builtin_theme_json_loads_successfully`) che carica davvero tutti e 22 i JSON incorporati
e verifica che il registro cresca oltre i 2 default — avrebbe intercettato questo bug in CI se fosse
esistito prima.

## Follow-up richiesto dall'utente: cartella temi personalizzati

Dopo il fix del bug dei 22 temi, l'utente ha chiesto di poter aggiungere temi propri. Aggiunta una
sottocartella `themes/` accanto a `settings.toml` (stesso `directories::ProjectDirs`), dove l'utente può
depositare file `.json` nello stesso formato `ThemeSet` dei temi bundled. Caricata all'avvio e di nuovo
ogni volta che si apre la finestra Impostazioni (`SettingsWindow::new`) — non serve riavviare l'app dopo
aver aggiunto un file, basta riaprire Impostazioni. Nessun file-watcher (a differenza del rimosso
`watch_dir` di STEP 5.9): una scansione all'apertura è semplice, economica, e non dipende da un percorso
risolto nel modo sbagliato — esattamente il bug appena corretto per i temi bundled.

Un bottone "Open themes folder" nella pagina Appearance apre la cartella nel file manager di default
tramite `gpui::App::reveal_path` (sul portale desktop XDG su Linux, Finder su macOS, Explorer su
Windows — API reale, verificata leggendo `crates/gpui_linux/src/linux/platform.rs` nel checkout pinnato,
non assunta).

Il dropdown del tema è stato ricostruito a mano (non più `SettingField::dropdown`, che accetta solo una
lista piatta `Vec<(value, label)>` senza supporto per sezioni) replicando il widget interno di
`gpui_component` (`Button` + `dropdown_menu_with_anchor`) per poter inserire le label "Bundled themes"/
"User themes" (`gpui_component::menu::PopupMenu::label`/`separator`, reali, non voci finte cliccabili).
La distinzione bundled/utente non viene dedotta a runtime (richiederebbe una nuova dipendenza
`serde_json` per ri-parsare `BUILTIN_THEME_JSONS`) ma da uno snapshot dei nomi già presenti nel registro
subito dopo il caricamento dei temi bundled e prima di quello dei temi utente (`snapshot_bundled_theme_names`,
un nuovo `Global` interno a `ui::settings`) — l'ordine di queste due chiamate in `main.rs` è quindi
significativo, non solo incidentale.

**Test**: `load_themes_from_dir_loads_valid_json_and_skips_invalid_or_non_json` (riusa un file tema
vendored reale invece di inventare JSON a mano, per non dover conoscere lo schema colori completo di
`ThemeConfig`) e `load_themes_from_dir_is_a_noop_for_an_empty_directory`.

**Bug reale trovato dall'utente subito dopo, stessa sessione**: il dropdown del tema non scrollava più.
Causa (verificata leggendo `PopupMenu::render`, `popup_menu.rs:1358-1375` nel checkout pinnato, non
assunta): senza `.scrollable(true)` il menu non applica nessun `max_h`/`overflow_y_scroll`/scrollbar —
renderizza semplicemente alla sua altezza naturale piena, e con "Follow system" + 2 default + 22 temi
bundled + le label di sezione (più eventuali temi utente) la lista è abbastanza lunga da finire fuori
schermo senza alcun modo di raggiungere le voci in eccesso. Il dropdown ricostruito a mano non chiamava
`.scrollable(true)` da nessuna parte (a differenza di quanto un widget generico avrebbe potuto fare
implicitamente). Fix: `menu.scrollable(true)` alla fine della catena di costruzione del menu.

## Copertura test e qualità

452 test totali, tutti verdi nel devcontainer. `cargo clippy --all-targets` pulito (solo il warning
preesistente non correlato `CodeBlock`, presente da STEP precedenti). Binario avviato per 8s nel
devcontainer (`timeout 8 ./target/debug/rumble`, fallback software Vulkan `lvp_icd`): nessun panic,
degrado grazioso "nessun dispositivo audio" atteso in questo ambiente sandboxato.

## Verifica dal vivo (non fatta in questa sessione)

Non è stato possibile testare interattivamente in questo ambiente (nessun tool di screenshot/click
funzionante sul compositor reale dell'utente, stesso limite già incontrato in STEP 8). Da verificare dal
vivo:
- Il dialogo di conflitto scorciatoie (cattura → riassegnazione → annullamento) sulla pagina Shortcuts.
- La soppressione delle scorciatoie mentre si scrive in chat (coperta da un test automatico, ma non
  osservata su un display reale).
- Il selettore di tema sulla pagina Appearance, incluso il comportamento dopo un cambio di tema
  chiaro/scuro del sistema operativo con un tema fissato.
- Il ripristino di dimensione/posizione della finestra tra un riavvio e l'altro.
- Il dialogo di conferma uscita mentre connessi a un server.
