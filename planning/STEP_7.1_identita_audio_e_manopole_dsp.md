# STEP 7.1 — Setup iniziale identità e canali audio, manopole DSP

Step intermedio non pianificato in origine (vedi PLAN.md), aperto durante il grilling di apertura di
STEP 8 ("Server list & preferiti"): la domanda "il form aggiungi-preferito include già un picker di
identità?" ha fatto emergere che né la gestione identità (backend pronto da STEP 3, mai collegato a una
UI) né la selezione dispositivo audio (nello scope originale di STEP 9) esistevano ancora, e che gli
env-var temporanei introdotti da STEP 6b/6c (`RUMBLE_TRANSMIT_MODE`, `RUMBLE_VAD_THRESHOLD`, `RUMBLE_AEC`,
`RUMBLE_PTT_KEY`) restavano l'unico modo di configurare la pipeline vocale/DSP. Il piano completo emerso
dal grilling (incluso lo schema "niente `Arc<Mutex<VoiceOptions>>`" corretto su richiesta esplicita
dell'utente) è registrato nel nuovo paragrafo STEP 7.1 di `PLAN.md`; questo documento ne descrive
l'attuazione. **STEP 8 resta in sospeso**, riprende ora che questo step è chiuso.

## Cosa è stato fatto

### Identità
- `main.rs::ensure_default_identity` — se `IdentityStore::list()` è vuota al boot, genera in silenzio
  una prima identità (`store.generate("rumble")`) e la marca attiva in `SettingsStore`, mirror esatto del
  `CertWizard::generateNewCert()` silenzioso dell'originale (`main.cpp`) — nessun wizard forzato.
- Nuova pagina "Identità" in `ui::settings`: lista delle identità (`IdentityStore::list()`), azioni
  "Usa questa" (marca attiva, persistito in `Settings::active_identity_path`), "Elimina", "Crea nuova
  identità", "Importa dal backup di Mumble" (visibile solo se `identity::find_official_backup()` trova
  il file — riusa `mumble_compat`, già pronto da STEP 3, nessuna modifica lì).
- `main.rs::auto_connect_identity_from_env` (l'hook di test manuale già esistente) ora, in assenza di
  override via env-var, ricade sull'identità attiva scelta in `ui::settings` invece che "la prima dello
  store" — avvicina l'hook temporaneo al comportamento reale che STEP 8 userà.

### Dispositivi audio
- Nuovo `audio::AudioController` (in `audio::mod`), sostituisce la tupla `VoiceIo`+`VoiceEndpoints` che
  `main.rs` teneva da STEP 6b. `open()` apre input/output per nome (o default di sistema se `None`,
  invariato). `set_input_device`/`set_output_device` riaprono **solo** lo stream `cpal` interessato e
  iniettano il nuovo capo dell'anello `rtrb` dentro l'`Arc<Mutex<VoiceEndpoints>>` — lo stesso `Arc` già
  condiviso col thread di rete da STEP 6b, che non nota nulla del cambio.
- `audio::capture`/`audio::playback`: `build_input_stream`/`build_output_stream` (solo dispositivo di
  default) diventati `build_input_stream_on(device)`/`build_output_stream_on(device)`; le vecchie
  varianti "solo default" sono state rimosse (nessun chiamante rimasto — `AudioController` è l'unico
  punto che apre stream, sempre passando un `Device` esplicito).
- `audio::device`: `list_input_device_names`/`list_output_device_names` (enumerazione), `input_device_by_name`/
  `output_device_by_name` (lookup per nome esatto, errore `DeviceNotFound` se assente — mai un fallback
  silenzioso a un dispositivo diverso da quello richiesto). `Device::name()` (deprecato in `cpal` 0.17.3 a
  favore di `description().name()`) sostituito da un piccolo helper interno, per evitare un nuovo warning.
- Pagina "Dispositivi audio" in `ui::settings`: due dropdown (Input/Output) con "Predefinito di sistema" +
  i nomi reali enumerati da `cpal`; ogni cambio salva su `SettingsStore` **e** chiama `AudioController`
  subito (a caldo).
- **Limite accettato e dichiarato** (in PLAN.md e nel codice): se il nuovo output ha un conteggio canali
  diverso dal precedente, il `Mixer` di una connessione già attiva (dimensionato una volta sola
  all'avvio della connessione, `net::bridge::drive_connection`) resta sul conteggio vecchio fino alla
  prossima riconnessione — degrado audio, non un crash. Stessa categoria dell'assenza di resampler di
  STEP 6b.

### Manopole DSP (pagina "Voce")
- `audio::dsp::NsLevel` (Off/Low/Moderate/High/VeryHigh) — nuovo, sostituisce l'hardcoded
  `NoiseSuppressionLevel::High`. `DspStage::new` guadagna parametri `ns_level`/`agc_enabled`/
  `agc_max_gain_db`; `gain_stage` è ora `Option<AudioProcessing>` (AGC disattivabile — prima sempre
  attivo).
- `net::voice::VoiceOptions` guadagna `ns_level`/`agc_enabled`/`agc_max_gain_db`; `TransmitMode`/
  `VoiceOptions`/`NsLevel` guadagnano `Serialize`/`Deserialize` per la persistenza diretta dentro
  `state::settings::Settings` (nessun enum "ombra" duplicato per la UI — la UI traduce solo dove serve,
  es. il campo separato `Settings::ptt_key`, che non fa parte di `VoiceOptions`).
- `VoicePath::update_options` — ricostruisce `dsp`/`transmit_mode`/`vad`/`vad_gate` sul posto; economico
  (nessun I/O device, solo allocazioni `sonora`).
- Campi esposti: modalità trasmissione (Ptt/Voice/Continuous), tasto PTT, soglia VAD, cancellazione eco
  on/off, livello soppressione rumore, controllo automatico guadagno on/off + guadagno massimo (dB).
  Non un widget "slider" letterale — `gpui_component::setting`'s `NumberInput` (stepper con min/max/step)
  copre lo stesso caso d'uso (regolazione numerica vincolata) senza costruire un elemento custom.

### Applicazione a caldo, senza `Arc<Mutex<VoiceOptions>>`
Corretto durante il grilling su richiesta esplicita dell'utente ("l'uso di `Arc` è un anti-pattern in
Rust, verifica altri anti-pattern ed evitali") — la prima proposta usava `Arc<Mutex<VoiceOptions>>`,
sostituita con lo schema a canale già esistente in `net::bridge`:
- `NetCommand::UpdateVoiceOptions(VoiceOptions)` — `command_loop` lo riceve sul canale già esistente e
  aggiorna una variabile locale posseduta (non condivisa), usata per ogni *nuova* connessione.
- `ConnectionCommand::UpdateVoiceOptions(VoiceOptions)` — raggiunge la connessione *attiva* esattamente
  come `SetPushToTalk` già fa, chiamando `VoicePath::update_options` dentro il loop `drive_connection`
  già esistente.
- `NetworkBridge::set_voice_options` invia su **entrambi** i canali (una singola chiamata non può
  raggiungere sia la variabile locale di `command_loop` sia una connessione attiva già in corso, dato
  che `command_loop` non possiede un sender verso il canale `ConnectionCommand`).
- `AudioController`'s `Arc<Mutex<VoiceEndpoints>>` **non è stato toccato**: è un caso legittimo di `Arc`
  in Rust (stato condiviso realmente fra il thread callback `cpal` e il thread di rete, con lifetime
  imprevedibile — l'`Arc` esisteva già da STEP 6b, questo step lo *riusa*, non ne introduce uno nuovo).
  Verificato che nessun altro `Arc` è stato aggiunto in questo step.

### UI
- `ui::settings` (nuovo modulo): finestra singleton (`WindowHandle<Root>`, stesso pattern riciclabile di
  `ui::image_viewer`), basata su `gpui_component::setting::Settings` — sidebar a pagine + ricerca
  incorporata, mai usato prima in questo progetto, scoperto leggendo il sorgente vendorizzato (nessun
  widget "slider" nel modulo `setting`, solo Switch/Checkbox/NumberInput/Input/Dropdown/Element — vedi
  sopra). A differenza di `ui::talking_ui`/`ui::image_viewer` (chrome custom, niente `Root`), questa
  finestra usa `TitleBar`+`Root::new` come la finestra principale, perché i campi `Input`/`NumberInput`/
  dropdown del widget `setting::Settings` sono widget interattivi `gpui-component` che assumono la radice
  della finestra come `Root` (stessa regola già in "Linee guida UI/UX" di PLAN.md) — guadagna gratis
  minimizza/massimizza/chiudi nativi, niente chrome fatto a mano.
- `ui::app_menu`: nuova voce "Impostazioni..." sopra il toggle "Talking UI" esistente, apre/porta in
  primo piano la finestra impostazioni. `init` guadagna due parametri (`net_bridge`, `audio_controller`).

## Deviazioni dal piano concordato in grilling

- Nessuna deviazione di sostanza. Un solo aggiustamento tecnico non ri-discusso col utente (non un cambio
  di design): le manopole numeriche descritte come "slider" nel grilling sono rese con `NumberInput`
  (stepper con min/max/step), il tipo di campo che `gpui_component::setting` offre nativamente per una
  regolazione numerica vincolata — nessuno slider letterale nel modulo `setting`, e costruirne uno
  custom (`SettingField::element`) per questo solo scopo sarebbe stata un'astrazione in più senza un
  bisogno reale.

## Copertura test

244 test totali (da 239 prima di questo step — 5 nuovi):
- `net::voice`: `update_options_switches_transmit_mode_on_a_live_path`,
  `update_options_builds_a_vad_gate_only_under_voice_mode` — provano che l'hot-apply cambia davvero il
  comportamento osservabile di un `VoicePath` già costruito, non solo che il campo viene assegnato.
- `net::bridge`: `connection_command_update_voice_options_does_not_disrupt_a_live_voice_path` — un
  `ConnectionCommand::UpdateVoiceOptions` verso una connessione con un `VoicePath` reale (crypto/UDP,
  stesso rig del test CryptSetup già esistente) non rompe/blocca la connessione.
- `state::settings`: `step_7_1_setters_persist_across_a_fresh_store` (ogni nuovo setter salva e
  ricarica correttamente), `a_step_7_era_file_with_only_show_talking_ui_still_loads` (retrocompatibilità
  di un file `settings.toml` pre-STEP-7.1 — il punto cruciale della scelta `#[serde(default)]` a livello
  di container invece che per singolo campo).
- `audio::dsp`: tutti i test esistenti aggiornati alla nuova firma di `DspStage::new` (nessun nuovo test
  dedicato a `NsLevel`/AGC disattivabile — sono variazioni di configurazione dello stesso pipeline già
  ampiamente testato, non nuova logica).

**Non testato, dichiarato onestamente**: `audio::AudioController`/`audio::device` (I/O `cpal` reale,
enumerazione dispositivi reali) — nessun dispositivo audio nell'ambiente di build/CI (devcontainer),
stessa esenzione già accettata per `audio::capture`/`audio::playback` da STEP 6b. La UI di
`ui::settings` stessa (rendering `gpui-component`) — nessun test `gpui::TestAppContext` dedicato in
questo step, a differenza di alcuni STEP precedenti che ne avevano uno per un bug specifico da
riprodurre; qui non c'era un bug puntuale da isolare, solo superficie UI dichiarativa sopra logica già
testata altrove (`SettingsStore`, `AudioController`, `VoicePath::update_options`).

## Verifica dal vivo

Avvio reale (8s, dentro il devcontainer, con `VK_ICD_FILENAMES` per il fallback software Vulkan
richiesto in questo ambiente — vedi `.devcontainer/README.md`) confermato senza panic: identità
auto-generata silenziosamente, `SettingsStore` caricato, nessun dispositivo audio disponibile
nell'ambiente sandbox gestito correttamente come degrado (stesso messaggio `WARN` già presente da
STEP 6b, solo ora emesso da `AudioController::open` invece che da `open_voice_io`). **Non verificato dal
vivo in questa sessione** (ambiente senza cattura schermo Wayland — `wlr-screencopy-unstable-v1` non
supportato dal compositor annidato usato qui): l'aspetto/interazione reale delle tre pagine della
finestra Impostazioni (dropdown popolati, bottoni identità, hot-swap dispositivo, manopole DSP che
cambiano davvero il suono). Richiede conferma visiva dell'utente su un display reale, stesso schema di
nota aperta già usato per altri STEP UI (es. STEP 5.2).

## Note aperte per STEP successivi

- STEP 8 (server list & preferiti) riprende ora: il form "aggiungi preferito" può finalmente includere
  un dropdown identità (`IdentityStore::list()`), come concordato nel grilling.
- `AudioController::input_device_name`/`output_device_name` esistono ma non hanno ancora un chiamante
  (`#[allow(dead_code)]`, stesso trattamento di `NetworkBridge::disconnect`) — `ui::settings` mostra
  cosa c'è in `Settings` (persistito) invece di interrogare il controller per "cosa è aperto davvero
  ora", che restano sempre sincronizzati dato che `set_input_device`/`set_output_device` non falliscono
  mai parzialmente. Un futuro pannello diagnostico potrebbe preferire la fonte "verità live".
