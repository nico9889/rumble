# STEP 8.2 — Giro di bugfix da uso reale post-STEP-8.1

Stato: **fatto** (implementazione + test automatici; verifica interattiva dal vivo di alcuni punti
ancora da fare dall'utente — vedi "Verifica dal vivo" in fondo).

Aperto da una lista di 10 segnalazioni dell'utente dopo aver usato dal vivo `rumble` con STEP 8.1
completato. Sessione `/grill-me` dedicata: per ciascun punto, indagine nel codice (e nel client Qt
originale come riferimento read-only) **prima** di fare domande, poi una domanda di scoping alla volta
con raccomandazione. Due segnalazioni si sono rivelate, dopo indagine, più serie di come descritte
inizialmente dall'utente.

## 1. Self-mute non fermava davvero la trasmissione (più serio del previsto)

Segnalato come "spreco di risorse" (il cerchio "sta parlando" si illumina anche da muto). L'indagine ha
trovato qualcosa di più serio: `net::voice::VoicePath` non aveva **alcun** concetto di `self_mute` — era
tracciato solo in `RosterView`/`net::bridge` per mandare `UserState.self_mute` al server, a beneficio
della UI *degli altri client*. Nulla nella pipeline di cattura/encode/invio lo consultava. Confermato
contro il client Qt originale (`AudioInput.cpp:993-997`): `bMute` forza `bIsSpeech = false`
incondizionatamente, fermando la trasmissione reale, non solo l'indicatore. Prima di questo fix,
`rumble` poteva continuare a **inviare audio vocale reale al server mentre il microfono risultava
muto** — un bug di privacy, non solo estetico.

**Fix**: `VoicePath::set_self_mute` fa cortocircuitare `should_transmit` del tutto quando attivo (né
pacchetti inviati, né VAD calcolato — il probe del VU/mic-peak resta invece sempre attivo, per design
già esistente: "utile vedere la barra reagire prima di premere PTT", stessa logica di `drain_capture`).
`net::bridge`'s `ConnectionCommand::SetSelfMute` ora chiama anche `path.set_self_mute(...)` oltre a
mandare lo `UserState` al server.

## 2. Preset "Ultra" rompeva l'audio fino a riconnessione

Causa reale trovata nel sorgente di libopus (`opus_encoder.c`): il gestore di
`OPUS_SET_APPLICATION_REQUEST` rifiuta **qualunque** cambio di `application` una volta che l'encoder ha
codificato il primo frame (`!st->first && st->application != value` → `OPUS_BAD_ARG`) — non un bug del
wrapper `opus`/`librumble`, un vincolo reale e non aggirabile della libreria C. Il codice esistente
assumeva che l'hot-apply del preset fosse "risolto" da un accessor `librumble` già esistente
(`VoiceSession::set_encoder_preset`), ma quell'accessor delegava a `opus_encoder_ctl` sull'encoder live,
che fallisce sempre una volta iniziata la trasmissione. Non specifico a "Ultra": qualunque cambio di
preset che cambia l'`application` risolta (es. anche Low→Balanced) avrebbe lo stesso problema.

**Fix** (in `librumble`, `codec::Encoder::set_preset`): ricostruisce l'`opus::Encoder` da zero invece di
richiamare il CTL sul vivo, riapplicando il bitrate corrente al nuovo encoder (canali/sample-rate fissi
per tutta la vita dell'encoder comunque). `VoicePath::update_options` in `rumble` resta invariato — il
fix è interamente dentro `librumble`.

## 3. Input numerici che si stringono a finestra larga

Causa trovata leggendo `gpui_component::setting::SettingItem::render_item`: la riga è
`h_flex().justify_between()` con la colonna titolo limitata a `.max_w_3_5()` (60%) e la colonna del
campo senza alcuna larghezza esplicita — `.w_full()` di `NumberInput` significa solo "riempi quello che
`div#field` risulta essere", che a finestra larga viene compresso invece di crescere.

**Fix**: `number_field` avvolge il `NumberInput` in un `div().min_w(px(140.))` — un pavimento che un
elemento flex non può attraversare indipendentemente dal calcolo del contenitore esterno. **Non
verificabile automaticamente** (comportamento di layout flex reale), da confermare ridimensionando una
finestra vera.

## 4. Messaggio di benvenuto del server mai stampato

`HandshakeOutcome.welcome_text` (da `ServerSync`) era già decodificato da `librumble` ma mai letto da
`rumble`. `ServerConfig.welcome_text` (l'altro punto in cui il client originale lo legge,
`MainWindow::msgServerSync`/`msgServerConfig`) veniva scartato allo stesso modo.

**Fix**: nuovo `NetEvent::WelcomeText(String)`, emesso da entrambe le fonti (mai se il testo è vuoto,
mirror di `!str.isEmpty()` dell'originale) e mostrato via `ChatLog::push_sanitized_system_message` (il
testo passa per `chat::sanitize`, non mostrato come tag grezzi — gli admin spesso ci mettono HTML vero,
e l'originale lo renderizza come rich text).

## 5. Stato mute del microfono non persistito

`state::Settings` non aveva alcun campo `self_mute`/`self_deaf` — lo stato viveva solo in
`RosterView`, perso a ogni riavvio. Il client originale persiste `Settings::bMute`/`bDeaf`.

**Fix**: nuovi campi `self_mute`/`self_deaf` in `Settings` (save-on-change, stesso pattern di ogni altro
campo). `RosterView::new` li legge per inizializzare subito la toolbar; `toggle_self_mute`/
`toggle_self_deaf` li persistono a ogni click; rinviati al server a ogni `NetEvent::ServerConnected`
(il server non ha memoria di una sessione precedente).

## 6. Link/Unlink entrambi nel menu contestuale del canale

Verificato che il client Qt fa esattamente lo stesso (`MainWindow.cpp:2701-2706`): entrambe le voci
sempre presenti, abilitate solo dal permesso ACL, non dallo stato di link reale — lo screenshot
dell'utente mostrava lo stub STEP 8.1 correttamente disabilitato (grigio), non un bug di rendering.
**Nessuna modifica di codice**: nota di design registrata nel paragrafo STEP 11 di `PLAN.md`, da
rivalutare quando queste voci diventano reali.

## 7. "Copy" dal menu del log non faceva nulla senza selezione

Il "Copy" a livello di contenitore (`#chat-log`, dal giro STEP 8.1) funziona solo con una selezione di
testo già attiva — comportamento corretto ma non quello che l'utente si aspettava cliccando col destro
direttamente su un messaggio.

**Fix**: ogni bolla-messaggio ha ora il proprio context menu con "Copy message", che copia sempre il
testo di quel messaggio specifico indipendentemente da qualunque selezione. Nuovo
`chat::model::Document::to_plain_text()` (formattazione scartata, un link mantiene il testo visibile non
l'href, un'immagine diventa il placeholder `[image]`). Il menu a livello di contenitore resta per
Select All/Clear quando si clicca in un'area vuota.

## 8. Identità importate mostravano un'etichetta poco significativa

L'import "from file" derivava l'etichetta di default dal nome del file sorgente
(`default_label_for_path`), potenzialmente arbitrario; l'import "from Mumble backup" aveva l'etichetta
hardcoded a `"imported"`. Nessuno dei due leggeva il Common Name del certificato.

**Fix**: `import_official_backup` legge ora il CN del certificato (`x509-parser`, promosso da
dev-dependency a dipendenza reale — già risolto transitivamente via `p12-keystore` comunque) e lo usa
sempre quando presente, anche se è il valore generico "Mumble User" che questo stesso client usa come
fallback per un CN vuoto in fase di generazione (decisione esplicita dell'utente: un CN riconoscibile
batte comunque un'etichetta illeggibile). Ricade sull'etichetta di default (comportamento attuale) solo
quando il certificato non ha alcun CN.

## 9. Nessun fallback TCP quando UDP si perde

Limite noto e già documentato da STEP 6b: l'invio voce andava sempre e solo sul socket UDP reale,
indipendentemente dallo stato "confermato" — quindi la voce smetteva di funzionare del tutto quando UDP
non era raggiungibile (NAT restrittivo, perdita temporanea), anche se la ricezione via tunnel TCP
funzionava già gratis. L'utente ha corretto la mia stima iniziale di scope: la logica di decisione
esisteva già, testata, in `librumble` (`udp::UdpFallbackPolicy::should_tunnel_over_tcp`, mai
consultata da `rumble`), e i byte del pacchetto audio sono già transport-agnostic per design
(`VoiceSession::encode_audio_frame`'s doc). L'unico pezzo mancante era una funzione sottile per scrivere
quei byte già corretti come frame `UdpTunnel`.

**Fix**: nuovo `Connection::send_udp_tunnel` in `librumble` (espone il primitivo `tcp::write_frame` già
esistente). `VoicePath::send_frame` diventa `encode_frame` (solo encoding, nessun I/O) così
`drive_connection` — l'unico punto con accesso sia al socket UDP che alla `Connection` TCP — sceglie il
trasporto in base a `path.udp.confirmed()`, tornando a UDP automaticamente appena i ping lo riconfermano.

## 10. Log di "Buffer underrun" alla perdita di connessione

Ridimensionato dopo chiarimento dell'utente: non spam continuo, solo 2 messaggi al momento reale della
disconnessione — probabile falso allarme legato al bug #9 (senza fallback TCP, un drop UDP poteva
degradare fino a interrompere il flusso audio del tutto). **Nessuna modifica**: l'utente ha
correttamente segnalato che sospendere lo stream sarebbe ora pericoloso (con il fallback TCP di #9, la
connessione può restare viva anche con UDP compromesso, e lo stream deve restare pronto a riattivarsi
subito). Da riverificare dal vivo dopo aver validato la fix di #9; riaperto solo se lo spam si ripresenta.

## Test coverage

409 → 416 test totali (dichiarato onestamente). Coperti con test automatici: self-mute che blocca
`drain_capture` anche in modalità Continuous, encoder che sopravvive a un cambio di preset dopo il primo
frame codificato (regression test diretto sul bug reale), `Connection::send_udp_tunnel` che scrive i
byte grezzi verbatim, `NetEvent::WelcomeText` da entrambe le fonti (incluso il caso vuoto→nessun
evento), persistenza `self_mute`/`self_deaf`, CN del certificato che vince sull'etichetta di default,
`Document::to_plain_text` (formattazione/link/immagine/break/blocchi multipli).

**Non testato automaticamente**: il fix del layout degli input numerici (comportamento flex reale di
`gpui`), l'instradamento UDP-vs-tunnel dentro `drive_connection`'s pump tick (la logica dei singoli
pezzi — encoding puro, scrittura del frame tunnel, default di `UdpPolicy` — è testata separatamente, ma
non esiste un test end-to-end che feed audio reale attraverso `drive_connection` e osservi quale
trasporto viene scelto — costruire quell'harness richiede simulare `audio::VoiceEndpoints` con un ring
di cattura reale, giudicato non necessario dato il rischio/costo).

## Verifica dal vivo

Build/test/clippy puliti nel devcontainer per ogni fix. **Da verificare interattivamente dall'utente**
(nessun tool di controllo GUI disponibile in questa sessione):
- Il layout degli input numerici a finestra larga (#3) — unico punto con incertezza reale sulla causa
  esatta, il fix è un'ipotesi ragionevole ma non confermata.
- Che l'audio smetta davvero di essere inviato mentre muti (#1) — verificabile ad esempio osservando il
  traffico di rete o chiedendo a un secondo client se sente ancora audio da un client mutato.
- Che il preset Ultra non rompa più l'audio a connessione attiva (#2).
- Il fallback TCP quando UDP viene bloccato artificialmente (#9) — richiede un modo di bloccare/simulare
  la perdita UDP per un test reale.
- Il messaggio di benvenuto (#4), la persistenza del mute (#5), "Copy message" per-messaggio (#7),
  l'etichetta CN per un'identità importata (#8) — tutti a basso rischio ma mai cliccati/osservati
  davvero in una finestra reale.
