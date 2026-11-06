# STEP 6b — Percorso voce core

Obiettivo dichiarato in PLAN.md: **sentirsi davvero**. Diviso in 5 fasi via `/grill-me` prima di
iniziare (vedi il piano approvato in sessione); ogni fase ha il proprio commit, build/test/clippy
puliti prima di passare alla successiva, e una verifica dal vivo contro il server di test reale
non appena c'era qualcosa di udibile da verificare.

## Cosa è stato fatto

**Fase 1 — UDP + `VoiceSession` in `drive_connection`, sorgente sintetica.** `net::voice::VoicePath`
possiede una `VoiceSession` per connessione più le due policy che `librumble/porting/STEP_9.md`
lascia esplicitamente al chiamante: `UdpPolicy` (`udp_confirmed`, confermato solo da un
`VoiceEvent::Ping` arrivato sul socket vero, mai dal tunnel TCP) e `ResyncPolicy` (5 decrypt falliti
entro un cooldown di 5s → `build_resync_request`). `drive_connection` guadagna un parametro opzionale
`voice_setup`; tre nuovi bracci del `select!` (recv UDP, pompa ogni 20ms, ping/policy UDP), ciascuno
con la guardia `if` di `tokio::select!` così restano semplicemente mai pollati quando la voce non è
disponibile — i sei test `duplex` esistenti passano `None` e restano invariati. `Message::CryptSetup`/
`UdpTunnel`, prima scartati nel braccio catch-all, ora instradano verso `apply_crypt_setup_update`/
`decode_packet`; il `Ping` TCP di keepalive porta ora `PingStats` reali da `crypt_state()` invece del
default a zero.

**Fase 2 — playback jitter-bufferizzata reale.** `audio::jitter::JitterBuffer`/`SpeakerStream`: un
buffer per `sender_session`, riordinato per `frame_number` (un contatore di *posizione campione*, non
di pacchetto — upstream lo incrementa una volta ogni 10ms, quindi un pacchetto da k frame occupa
`[frame_number, frame_number+k)`, e un buco di k frame mancanti è esattamente k·480 campioni di
silenzio, non k pacchetti). Prebuffer fino a un target prima di suonare, target che cresce su
underrun (con tetto), scarta i frame più vecchi oltre una soglia, chiude una talk spurt su
`is_terminator` o su timeout (terminator perso). Un reset di `frame_number` molto indietro rispetto
al cursore è trattato come il reset di `iFrameCounter` di upstream dopo 500 frame silenziosi, non
come una valanga di frame "in ritardo" — caso di correttezza reale, coperto da un test dedicato.
`audio::mixer::Mixer` accumula in `f32` (`1.0 == i16::MAX`, ~24 bit di margine: la somma non va mai in
overflow qualunque sia il numero di parlanti), clippa una sola volta alla fine, espande da mono al
layout canali del device. `audio::device`/`playback` sono deliberatamente sottili (non testabili,
serve un device reale — PLAN.md lo elenca già tra gli ambiti legittimamente scoperti): il callback di
output fa solo `pop` da un `rtrb::Consumer` e azzera gli underrun, nessuna allocazione/lock/blocco.

**Fase 3 — cattura microfono + push-to-talk.** `audio::capture::CaptureDrain` (puro, testato contro
un `rtrb::RingBuffer` vero) preleva frame interi da 20ms tenendo la coda parziale;
`flush_padded` azzera il resto per emettere il terminator alla rilascio senza aspettare il prossimo
confine. `VoicePath::drain_capture` è deliberatamente sincrona (nessun I/O sul socket) così il
chiamante può eseguirla tenendo il guard del mutex di `VoiceEndpoints`, per poi fare `await` solo
sull'invio effettivo *dopo* averlo rilasciato — un `std::sync::Mutex` non va mai tenuto attraverso un
`.await`. Il ring di cattura è drenato sempre, indipendentemente da PTT (così non trabocca a
trasmissione spenta); i frame sono scartati quando non si trasmette. `ConnectionCommand::
SetPushToTalk`/`NetworkBridge::set_push_to_talk` seguono lo stampo di `MoveToChannel`/`SetSelfMute`.
Tasto hold-to-talk (`F8` di default, override `RUMBLE_PTT_KEY`) via `on_key_down`/`on_key_up` sulla
radice di `RumbleWindow` — non un binding ad azione, perché le azioni di `gpui` scattano solo al
key-down e il PTT ha bisogno anche del fronte di rilascio; `is_held` filtra l'auto-repeat del
sistema operativo.

**Fase 4 — indicatore "sta parlando", suoni PTT, `NetEvent` restanti.** `NetEvent::TalkingChanged`:
per l'utente locale scatta direttamente dal fronte del comando `SetPushToTalk` (immediato, non
aspetta il prossimo tick della pompa); per ogni parlante remoto viene drenato ogni tick da
`JitterBuffer::take_talking_changes` (accumulato da `push()` indipendentemente da un eventuale
render in quel tick, quindi drenato incondizionatamente). Confluisce in `Roster::apply_talking`
(no-op silenzioso su sessione sconosciuta) e `User::talking`, mostrato nel roster col token tema
`green` + peso semibold (linee guida UI di PLAN.md: mai colori hardcoded) — lo stesso evidenziatore
dell'originale, non una convenzione nuova. `SoundEvent::PttOn`/`PttOff` (asset già presenti dallo
STEP 1, mai referenziati) suonati otticamente dal fronte del tasto stesso, stesso precedente di
`SelfMute`/`SelfDeaf` (nessun echo dal server per nessuno dei due).

**Fase 5 — rifiniture.** Il deafen ora silenzia l'ascolto: il render del `Mixer` continua comunque
(così il jitter buffer di ogni parlante continua a drenare normalmente e il rilevamento
parla/non-parla resta corretto anche da sordo) ma l'audio mixato viene scartato invece di essere
spinto al device. `scripts/run-with-certificate.sh` guadagna `RUMBLE_PTT_KEY` (letta direttamente da
`main.rs`, nessun prefisso `RUMBLE_AUTO_CONNECT_*` necessario).

## Limiti accettati (da PLAN.md, non affrontati in questo STEP)

- **Invio via UDPTunnel-su-TCP impossibile**: `Connection::send_raw` richiede `M: prost::Message`
  mentre il payload del tunnel è byte grezzi, e `Connection` non espone `&mut S`. La *ricezione* via
  tunnel funziona gratis; l'invio no — reso visibile all'utente via `NetEvent::UdpStateChanged`
  invece di fallire in silenzio.
- **Nessun resampler**: si richiede al device una config nativa a 48kHz in `f32`; altrimenti
  `AudioError::UnsupportedConfig` con le sample rate realmente supportate, non audio distorto in
  silenzio.

## Semplificazioni consapevoli, aperte per lo STEP 6c

- **Buchi nel jitter buffer riempiti di silenzio, non PLC Opus**: `VoiceSession` possiede i decoder
  per-mittente e non espone un ingresso "decodifica un pacchetto perso" — servirebbe un'aggiunta a
  `librumble`.
- **Target adattivo del jitter buffer solo in salita**: un underrun alza il target (fino a un tetto),
  non esiste una discesa gentile quando la rete torna stabile — non necessario per provare
  l'obiettivo di questo STEP, ma un peggioramento di rete permanente lascerebbe la latenza più alta
  del necessario.
- **Mixing hard-clip, nessun limiter/AGC**: DSP vero, esplicitamente scope dello STEP 6c insieme a
  AEC/NS/VAD (la libreria non è ancora scelta, PLAN.md lo dichiara già).
- **`open_voice_io` è tutto-o-niente**: input e output falliscono insieme se uno dei due manca,
  invece di modellare disponibilità parziale (es. solo altoparlanti, niente microfono) — scelta
  deliberata per tenere il codice semplice in questo STEP.

## Verifica dal vivo (contro il server di test reale, identità `TestBot` di `pymumble-typed`, canale 1)

Ogni fase è stata verificata dal vivo non appena c'era qualcosa di verificabile, non solo a fine
STEP:
- **Fase 1**: tono sintetico a 440Hz trasmesso continuamente, udito dall'utente con un client Mumble
  reale nello stesso canale — prova l'intera catena encode/OCB2-encrypt/send/relay/decrypt prima di
  toccare un device audio.
- **Fase 2**: rumble lanciato con un device di output reale (host, non devcontainer — vedi nota
  sotto), l'utente conferma "sento l'audio degli altri client" — jitter buffer + mixer + playback
  reali confermati end-to-end.
- **Fase 3**: microfono reale catturato, PTT premuto, l'utente si sente da sé attraverso l'altro
  client — percorso di cattura confermato in entrambe le direzioni.

**Nota d'ambiente, non un bug**: il devcontainer non ha un ponte ALSA→PipeWire installato
(manca `pipewire-alsa`/`libasound2-plugins`), quindi `cpal::default_output_device()`/
`default_input_device()` non trovano nulla lì dentro nonostante il socket PipeWire sia montato. La
sessione desktop reale dell'utente (Wayland + PipeWire) ha invece tutto il necessario — il binario
già compilato nel devcontainer (stesso filesystem condiviso) gira perfettamente lanciato
direttamente sull'host. Non è stato modificato il `Dockerfile` per questo — fuori scope di questo
STEP, il devcontainer resta pensato principalmente per build/test/clippy riproducibili, non per
verifica audio dal vivo.

**Confermato dal vivo su Wayland** (non solo ipotizzato): il tasto PTT non viene proprio consegnato
all'applicazione quando la finestra non ha il focus — non un bug di `rumble`/`gpui` ma il modello di
sicurezza di Wayland stesso (nessun client può osservare input fuori dal proprio focus senza l'API
`GlobalShortcuts` di `xdg-desktop-portal`, mediata dal compositor). Le scorciatoie globali restano
STEP 12.

**Aiuto temporaneo di sessione, da non riusare senza motivo**: due hook env aggiunti a `main.rs`
esclusivamente per questa verifica — `RUMBLE_AUTO_CONNECT_CERT_DER_PATH`/`KEY_DER_PATH` (presenta
un'identità DER cruda, bypassando `IdentityStore`/PKCS#12, per usare l'identità già registrata
`TestBot` di `pymumble-typed` senza importarla nello store persistente di questa macchina) e
`RUMBLE_AUTO_CONNECT_CHANNEL_ID` (si sposta in un canale specifico subito dopo il sync iniziale).
Stessa categoria degli altri hook `RUMBLE_AUTO_CONNECT_*` già presenti — temporanei, superati da un
vero selettore di identità/canale (STEP 8/9).

## Copertura test (214 test totali, da 174 a inizio STEP)

**Testato**: `audio::convert` (round-trip, saturazione ai limiti, espansione canali, riuso buffer);
`audio::mixer` (somma senza clipping, clipping invece di wraparound, silenzio esatto, riuso
accumulatore); `audio::jitter` (13 test: riordino, ritardo, buco = silenzio esatto, prebuffer,
underrun che alza il target con tetto, terminator che drena e rimuove, terminator perso che va in
timeout, overflow che scarta i più vecchi, reset di `frame_number` trattato come restart, frame da
60ms su sei blocchi da 10ms, molteplici parlanti sommano, conteggio contributori); `audio::capture::
CaptureDrain` (frame parziali, `flush_padded`) contro un `rtrb::RingBuffer` vero; `net::voice`
(`UdpPolicy`/`ResyncPolicy`, un round-trip su `UdpSocket` di loopback vero, `drain_capture` nelle sue
quattro varianti PTT); `net::bridge` (i sei test `duplex` originali invariati con `voice: None`, più
un nuovo test di integrazione che instrada un `CryptSetup` `UnexpectedShape` a metà connessione fino
alla risposta effettiva); `state::roster::apply_talking`; `state::ConnectionState::apply`'s no-op su
`TalkingChanged`.

**Non testato, dichiarato onestamente**: `audio::device` (selezione config) e i costruttori di
stream `cpal` — serve un device reale, assente nel devcontainer (PLAN.md lo elenca già); i callback
cpal stessi — thread realtime del sistema operativo; udibilità/latenza/eco end-to-end — verificate
manualmente dal vivo (vedi sopra), non da `cargo test`; il percorso tastiera del PTT — dipende dal
focus finestra e dalla consegna dei tasti della piattaforma (confermato manualmente, non
automatizzabile).

`cargo clippy --workspace --all-targets` pulito, a parte l'unico warning preesistente
(`chat::model::Block::CodeBlock`, non toccato da questo STEP) e `UdpPolicy::confirmed` — lasciato
`#[allow(dead_code)]` con motivazione esplicita come accessore naturale per una futura UI di
diagnostica (STEP 9), stesso precedente di `NetworkBridge::disconnect`.

## Addendum — feedback visivo "sta parlando" nel roster

Aperto subito dopo la chiusura dello STEP su richiesta esplicita dell'utente, una volta che la voce
era già ascoltabile dal vivo: mancava un modo per l'utente di *vedere* chi sta trasmettendo, utile
anche come diagnostica delle proprie sorgenti audio (se non si vede il proprio indicatore accendersi
premendo PTT, il problema è a monte, non nella rete).

**Verificato prima sul client originale** (`mumble/src/mumble/UserModel.cpp`), non assunto: scambia
del tutto l'icona di riga in base a `Settings::TalkState` (`talking_off`/`talking_on`/
`talking_alt`/`talking_whisper`/`talking_muted`, colori rispettivamente verde/blu/ambra/viola/grigio)
— non tocca mai un'eventuale immagine profilo, che nell'originale non è mai visibile nella riga
(solo nel tooltip, `UserModel.cpp:618-663`). Questo conferma quanto riportato dall'utente, ma non è
direttamente riusabile: `rumble` mostra sempre l'avatar/placeholder in quello slot (STEP 5.2), a
differenza dell'originale. Scelta finale (dell'utente, tra le due opzioni proposte): il bordo del
contenitore tondo dell'avatar si illumina col token tema `success` mentre l'utente sta parlando —
`Avatar` (`gpui-component`) disegna già un bordo di 1px (`.border_1().border_color(background)`,
`avatar.rs`), sostituito con `.border_2().border_color(cx.theme().success)` quando `User::talking`,
nessun hack di layout. Rimossa la precedente evidenziazione testuale verde+grassetto sul nome
(introdotta in Fase 4 di questo STEP) per non avere due segnali visivi concorrenti sullo stesso
stato.

**Bug reale trovato e corretto verificando dal vivo, non ipotizzato**: la richiesta collaterale di
"far arrivare i margini delle righe ai bordi del contenitore" ha rivelato un problema preesistente
(da STEP 5.2/5.5), non solo estetico. Rimuovere il `.px_2()` sul contenitore `uniform_list`
(aggiunto in STEP 5.5 per staccare lo sfondo evidenziato dal bordo della sidebar) non bastava da
solo — uno screenshot dal vivo ha mostrato lo sfondo sempre-attivo della riga canale
(`.bg(secondary)`, STEP 5.2) fermarsi comunque prima di entrambi i bordi. Causa reale: `uniform_list`
(`gpui`'s `elements/uniform_list.rs`) impagina ogni riga con `layout_as_root`, non come figlio flex
normale — un `ListItem` senza larghezza esplicita si dimensiona quindi al proprio contenuto invece di
estendersi allo spazio disponibile della riga. Corretto aggiungendo `.w_full()` a ogni `ListItem`
restituito da `render_row`, non con altro padding: le righe ora occupano l'intera larghezza
disponibile, e lo sfondo di ciascuna arriva davvero a entrambi i bordi della sidebar.

Nessun nuovo test automatizzato (puro rendering `gpui`, nessuna logica non-UI introdotta — motivo
valido quanto un elenco di test scritti, per la convenzione di PLAN.md); verificato dal vivo contro
il server di test reale in due passaggi (anello colorato confermato al primo tentativo; margini confermati
solo al secondo, dopo la correzione di `.w_full()`). 214 test totali (invariato), clippy pulito.
