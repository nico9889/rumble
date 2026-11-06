# STEP 6c — DSP voce: VAD vero, NS, AGC, AEC

Obiettivo dichiarato in PLAN.md: AEC/NS/AGC e VAD vero (energia/probabilità di voce), sul percorso
voce core costruito in STEP 6b. Diviso in 5 fasi via `/grill-me` prima di iniziare; ogni fase ha il
proprio commit, build/test/clippy puliti prima di passare alla successiva, e una verifica dal vivo
non appena c'era qualcosa di verificabile.

## Correzione di rotta: la libreria DSP

PLAN.md registrava, dalla sessione di grilling iniziale del progetto, `webrtc-audio-processing`
(bindings C++ del pacchetto `tonarino`) come scelta per AEC+NS+AGC. Prima di implementare, letto il
sorgente reale invece di fidarsi della README:

- **Nessun VAD.** `src/stats.rs` espone solo `echo_return_loss`, `echo_return_loss_enhancement`,
  `residual_echo_likelihood`, `delay_ms` — niente voice/vad/speech/probability, né nel crate né nel
  crate di configurazione separato. La riga "…and more!" della README è obsoleta: upstream WebRTC ha
  deprecato il VAD standalone anni fa.
- **Windows noto-rotto**, non solo non testato: `webrtc-audio-processing-sys/build.rs` non ha alcun
  ramo MSVC, la feature `bundled` richiede meson+ninja+pkg-config, e l'issue GitHub #34 "Windows
  build" è aperta dal 2023 senza soluzione.

Scartata data la priorità cross-platform dichiarata (anche se non testabile in questo ambiente) e il
VAD vero come obiettivo esplicito. Sostituita con **`sonora`/`sonora-agc2`**
(`github.com/dignifiedquire/sonora`): porting from-scratch di AEC3+NS+AGC2 di WebRTC, Rust puro,
nessuna dipendenza C/C++, CI upstream copre Linux/macOS/Windows/Android/iOS — la storia
cross-platform più solida fra tutte le opzioni valutate. Dipendenza `git` pinnata a un `rev` esplicito
su entrambi i crate (`70c673606e1db8442a8ba20659b2bc7355555274`) — a differenza del caso `gpui` di
STEP 5.9, qui il pin esplicito funziona: nessun'altra parte del grafo dipende già da `sonora`/
`sonora-agc2` con una sorgente diversa, quindi non c'è rischio di doppie istanze non unificate.

## Cosa è stato fatto

**Fase 1 — VAD reale + modo di trasmissione.** `audio::vad::Vad` incapsula il RNN-VAD di WebRTC
(`sonora-agc2::vad_wrapper::VoiceActivityDetectorWrapper`), nascondendo il suo vincolo a blocchi da
10ms dietro `analyze_20ms_frame` (split in due metà, probabilità massima delle due). `VadGate`
aggiunge isteresi: attacco immediato, rilascio dopo 200ms di probabilità sotto soglia continua.
`net::voice::TransmitMode` (`Ptt`/`Voice(soglia)`/`Continuous`, da `RUMBLE_TRANSMIT_MODE`) sostituisce
il solo `ptt_down` nella decisione di trasmissione di `VoicePath::drain_capture`. L'indicatore "sta
parlando" locale, che prima scattava dal fronte grezzo del tasto PTT, ora riflette la vera decisione
di trasmissione (`VoicePath::is_transmitting`) — necessario perché in modo `Voice`/`Continuous` le due
cose non coincidono più.

**Fase 2 — NS + AGC sul percorso di cattura, in due stadi separati.** `audio::dsp::DspStage` possiede
due istanze indipendenti di `sonora::AudioProcessing`: `suppress_noise` (sempre, su ogni frame
catturato, prima della decisione di trasmissione — il VAD analizza il segnale già ripulito) e
`apply_gain` (solo sui frame che hanno già superato quella decisione). **Bug reale trovato dal vivo,
non ipotizzato, e corretto su suggerimento diretto dell'utente**: una prima versione eseguiva NS+AGC
come un'unica pipeline, poi passava il risultato al VAD. Il guadagno adattivo dell'AGC2 "pompa" verso
l'alto durante i silenzi (non ha modo di distinguere "parlato quieto da amplificare" da "rumore quieto
da non amplificare"), quindi lo stesso click sintetico di tastiera leggeva ~0.70 di probabilità VAD da
fresco contro ~0.75 **e 2.6× più forte** dopo qualche secondo di silenzio che aveva lasciato salire il
guadagno. Separare le due pipeline risolve il problema alla radice: `apply_gain`, vedendo solo audio
realmente trasmesso, non ha mai l'occasione di pompare durante un silenzio.

**Fase 3 — tap far-end e stima del ritardo per l'AEC.** `Mixer::last_rendered_mono` espone il blocco
mono pre-interleave già accumulato — il riferimento far-end corretto per un unico percorso di eco
acustica (non la versione post-espansione per canale del device). `DspStage::process_render`/
`set_delay_ms` alimentano la *stessa* istanza `suppress_noise`, per rispettare l'ordine interno fisso
di WebRTC (HPF → AEC → NS → AGC2, tutti dentro un'unica chiamata `process_capture_i16`). Il ritardo è
la somma dei livelli di riempimento dei due ring (quanto audio bufferizzato separa ancora "deciso" da
"device") più un margine fisso per la latenza I/O del device — ricalcolato a ogni tick, non una
costante. `process_render` gira solo quando un blocco è davvero spinto al device: da sordo, l'audio
non arriva mai davvero all'altoparlante, quindi non c'è eco reale da modellare.

**Fase 4 — AEC acceso.** `Config.echo_canceller` in `DspStage::new`, dietro `aec_enabled` (da
`RUMBLE_AEC`, acceso di default, `off` per disattivarlo senza toccare le fasi 1-3). I parametri
`transmit_mode`+`aec_enabled` sono raggruppati in una nuova `VoiceOptions` per non far crescere oltre
la soglia di clippy il numero di argomenti di `drive_connection`.

**Fase 5 — chiusura.** Questo documento, `PLAN.md` aggiornato, `target/debug/rumble` +
`run-with-certificate.sh` (con `RUMBLE_AEC` documentata).

## Indagine approfondita: il tono hardware da ~1kHz

Durante la Fase 2, un test dal vivo ha riportato il VAD "sempre acceso" (poi, dopo la correzione del
bug AGC-prima-del-VAD, "volatile, a volte resta aperto a lungo su sessioni lunghe"), anche a volume
microfono azzerato via manopola hardware. Diagnosi completa, in ordine (nessun passaggio ha
richiesto una modifica di codice fino all'ultimo):

1. Grep sull'intero sorgente non-`#[cfg(test)]` per un eventuale generatore di tono/artefatto di test
   dimenticato — nessuno trovato.
2. Test sintetico esteso a minuti di sessione simulata (un `#[test]` può far avanzare `Instant`
   finti molto più veloce del tempo reale) — nessuna deriva/instabilità nella logica di gating stessa.
3. **Registrazione indipendente del microfono grezzo** (`parecord` sulla sorgente PipeWire reale,
   verificata via `pactl`, non assunta) ispezionata con `ffmpeg -af astats` e uno spettrogramma
   (`showspectrumpic`) — trovato un tono costante a ~1kHz (fischio elettrico della scheda audio USB),
   completamente indipendente da qualunque codice applicativo.
4. **Confronto A/B con rumble in esecuzione vs terminato** — spettro e RMS identici in entrambi i
   casi, escludendo che l'attività CPU/USB di rumble stesso influenzi il fenomeno.
5. La registrazione reale del tono, fatta girare attraverso la pipeline vera (`suppress_noise` →
   `Vad::analyze_20ms_frame`) per ~7 minuti simulati, converge a probabilità VAD **0.0000** — la NS
   lo sopprime completamente offline.
6. Su richiesta dell'utente, aggiunto un dump WAV temporaneo (`RUMBLE_DEBUG_DUMP_CAPTURE_DIR`, header
   scritto a mano, nessuna nuova dipendenza; rimosso a fine indagine) per confrontare direttamente
   quanto rumble cattura/processa dal vivo — confermata una riduzione reale di ~26dB in una sessione
   vera, con una texture residua di "rumore tonale" (artefatto noto e intrinseco degli algoritmi NS a
   sottrazione spettrale) come unico scarto residuo.

**Nessun bug di rumble trovato in questa indagine** — il tono è un carattere hardware reale, gestito
correttamente dalla pipeline NS. Vedi la memoria di progetto per il playbook di diagnosi completo,
riusabile per futuri sintomi audio "misteriosi".

## Limiti noti, dichiarati onestamente

- **Verifica dal vivo dell'AEC ancora pendente.** Richiede altoparlanti reali (mai cuffie — altrimenti
  non c'è eco da cancellare) e un secondo client Mumble nello stesso canale; rimandata esplicitamente
  dall'utente a una sessione futura. Il codice è completo, testato (231 test) e verificato stabile dal
  vivo (nessun crash, sessione normale) con l'AEC acceso di default — solo l'efficacia percettiva
  della cancellazione dell'eco resta da giudicare a orecchio.
- **Rumore tonale residuo.** Una texture a banda larga rimane in alcune finestre temporali dopo una
  soppressione pesante del rumore stazionario — limite noto e intrinseco degli algoritmi NS a
  sottrazione spettrale (anche quello di WebRTC), non affrontato oltre in questo STEP.
- **Nessuna correzione ulteriore della sensibilità base del VAD ai transienti a banda larga**
  (es. click di tastiera): anche senza alcuna amplificazione AGC, un transiente sintetico "fresco" ha
  già letto ~0.70 di probabilità — limite intrinseco di qualunque VAD di questa classe verso suoni
  acusticamente simili all'attacco di una consonante, non risolvibile senza un modello dedicato alla
  soppressione di rumore da tastiera (fuori scope).
- **Limiti già noti da STEP 6b, non toccati qui**: invio via UDPTunnel-su-TCP impossibile (la
  *ricezione* funziona gratis); nessun resampler (si richiede al device una config nativa a 48kHz).

## Copertura test (231 test totali, da 214 a inizio STEP)

**Testato**: `audio::vad` (isteresi del gate su probabilità sintetiche; il detector reale non va in
panic su silenzio/rumore a piena scala); `audio::dsp` (entrambi gli stadi non vanno in panic e
preservano la lunghezza del frame su silenzio/rumore a piena scala/input ripetuti; `suppress_noise`
converge davvero a un livello più basso su rumore stazionario sintetico; `process_render`/
`set_delay_ms` non vanno in panic entro e fuori l'intervallo valido; l'AEC acceso non richiede una
`process_render` precedente); `net::voice` (dispatch di `TransmitMode` su tutte e tre le varianti,
compreso il modo `Continuous` content-independent).

**Non testato via `cargo test`, dichiarato onestamente**: l'efficacia percettiva di NS/AGC/AEC — non
misurabile senza orecchio umano, solo dal vivo (vedi sopra); la latenza aggiuntiva introdotta dal DSP
— non misurata quantitativamente.

`cargo clippy --workspace --all-targets` pulito, a parte l'unico warning preesistente
(`chat::model::Block::CodeBlock`, non toccato da questo STEP).
