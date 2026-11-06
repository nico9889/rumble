# Feature mancanti per la parità con il client originale

Elenco di funzionalità presenti nel client Qt originale, non ancora pianificate in nessuno STEP di
`PLAN.md`, individuate durante l'esecuzione di uno STEP e posticipate di comune accordo con l'utente
(vedi la regola in `PLAN.md` → "Convenzioni"). Non è un backlog prioritizzato: ogni voce va ripresa con
una sessione `/grill-me` dedicata quando si decide di pianificarla in uno STEP vero e proprio.

## Individuate durante STEP 9 (grilling del 2026-07-30)

Emerse confrontando `GlobalShortcutType` (`mumble/src/mumble/GlobalShortcutTypes.h`) con le feature che
STEP 9 rende bindabili — queste sei non hanno *alcuna* feature sottostante in `rumble` oggi, non solo la
scorciatoia:

- **Controllo volume di uscita globale** (originale: `VolumeUp`/`VolumeDown`). `rumble` ha solo
  `LocalUserPrefs::local_volume`, un guadagno *per singolo utente remoto* (STEP 8.1) — non esiste un
  controllo di volume master per l'intero output.
- **Ricerca in-app** (originale: `ToggleSearch`, `Search::SearchDialog`). Nessun dialogo di ricerca
  (roster/canali/messaggi) esiste in `rumble`.
- **Whisper/Shout** (originale: `Whisper_Shout`, `ShortcutTarget` configurabile — parla verso un
  bersaglio specifico, es. un canale o un gruppo di utenti, invece che al canale corrente). Non
  implementato.
- **Listen to Channel** (ascolto collegato di un canale diverso da quello in cui si è entrati).
  Non implementato.
- **Invio messaggi di testo preimpostati** (originale: `SendTextMessage`/`SendTextMessageClipboard`,
  testo e bersaglio configurabili in anticipo, inviati con una scorciatoia). Non implementato — oggi
  l'unico modo di inviare un messaggio in `rumble` è comporlo a mano in `ui::chat`.
- **Riduci a icona nella system tray** (originale: `ToggleMainWindowVisibility`, richiede
  `bHideInTray`/`QSystemTrayIcon`). `rumble` non ha nessuna icona nella system tray né logica di
  minimize-to-tray.

## Individuate durante STEP 9, parte B (implementazione, 2026-07-30)

- **Always on top** per la finestra principale (originale: `LookConfig.ui`'s "Always on top mode").
  Non implementabile con l'attuale `gpui` 0.2.2: `WindowKind` non offre nessuna opzione live-togglable
  per una finestra normale (`PopUp`/`Floating` sono impostati una sola volta alla creazione della
  finestra, e `Floating` è comunque relativo a una finestra *parent*, che la finestra principale non
  ha). Anche a livello di piattaforma, su Wayland (target di sviluppo primario di questo progetto) il
  protocollo `xdg-shell` non espone affatto il concetto di "sempre in primo piano" per una finestra
  top-level normale — non è quindi solo una lacuna di `gpui`, ma un vincolo reale della piattaforma.
  Da rivalutare se in futuro emergerà un'API o un workaround diverso.

## Individuate durante STEP 9, parte B (grilling del 2026-07-30)

- **Personalizzazione aspetto della Talking UI** (originale: `LookConfig.ui`, gruppo "Talking UI" —
  colore di sfondo, sostituzione per nomi abbreviati, lunghezza massima del nome canale, dimensione
  font relativa, "always keep users visible"). La Talking UI di `rumble` (STEP 7) esiste già ma non ha
  nessuna di queste opzioni di personalizzazione — sottoprogetto a sé, distinto dalle "preferenze UI"
  generiche pianificate in STEP 9.
