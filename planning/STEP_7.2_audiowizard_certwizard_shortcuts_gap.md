# STEP 7.2 — Chiudere il gap AudioWizard/CertWizard/Shortcuts

Aperto da una sessione `/grill-me` esplicita a valle di STEP 7.1: l'utente ha confrontato STEP 7.1 punto
per punto con il client Mumble originale e ha segnalato 11 deviazioni/omissioni reali, chiedendo una
verifica sistematica sul sorgente originale prima di procedere. Le 11 voci, dopo verifica (due agenti di
ricerca in background su `mumble/src/mumble/AudioWizard.*`, `Cert.cpp`, `GlobalShortcut*.cpp`, tutti
confermati reali con citazioni file:riga) sono state tutte confermate e, dopo due round di triage con
l'utente, tenute **tutte** in scope per questo step (nessuna rimandata) — vedi la cronologia della
sessione per le due decisioni trasversali chieste esplicitamente all'utente: niente dipendenza JACK
(superata da PipeWire, già raggiunto in modo trasparente dall'host ALSA di `cpal`) e wizard dedicato a
schermate separate (non una riapertura della finestra Impostazioni).

## Come è stato eseguito

Su richiesta esplicita dell'utente ("delega un agente per ogni feature... falli lavorare in modo
sequenziale, non devono pestarsi i piedi"), l'intero lavoro è stato orchestrato come un `Workflow`
sequenziale di 11 stage — un agente per feature, ciascuno che legge PLAN.md e il codice reale prodotto
dagli stage precedenti (non solo il proprio brief), verifica build/test/clippy dentro il devcontainer
prima di finire, e committa la propria fetta. Prima volta in questo progetto che si usa `Workflow` per
del lavoro di implementazione multi-agente (non solo ricerca).

**Un fallimento reale gestito dal vivo**: lo stage 8 (VU-meter/VAD, il più tecnicamente nuovo — nessuna
plumbing cross-thread di stato live esisteva prima) è morto a metà risposta per un errore di connessione
API transitorio. Lo script del workflow non controllava il valore di ritorno di ogni `agent()` — un
agente morto restituisce `null`, non solleva un'eccezione — quindi la pipeline ha silenziosamente
proseguito con gli stage successivi (9, 10, 11) invece di fermarsi. Diagnosticato leggendo
`journal.jsonl` (non assunto dal solo messaggio d'errore dell'utente): 10 degli 11 stage completati e
committati, l'8° saltato senza lasciare traccia. Corretto rilanciando lo stage 8 come un `Agent`
standalone contro il codice già completo degli altri 10 (non un `resumeFromRunId`, dato che la pipeline
originale non era né in pausa né uccisa, ma ancora "in esecuzione" nel senso che aveva già proseguito
oltre il fallimento) — l'agente di recupero ha potuto riusare/estendere quanto già costruito da
`audio::loopback` (che aveva lasciato una nota esplicita "VU-meter non ancora presente") e da
`ui::audio_wizard` (stessa nota).

## Cosa è stato fatto (dettaglio completo in PLAN.md, sezione STEP 7.2)

Undici pezzi, in ordine di dipendenza:
1. Conversione di ogni stringa UI italiana rimasta (STEP 7, 7.1, 5.2) in inglese — passata di igiene
   prima che ogni agente successivo scrivesse nuova UI in inglese da subito.
2. Nome/email opzionali sulla generazione identità (mirror `CertWizard`, CN + SAN email via `rcgen`).
3. Import certificato da file arbitrario (file-picker nativo, non solo il backup auto-rilevato).
4. Widget di cattura tasto reale per il push-to-talk (`ui::keystroke_capture`, sostituisce il campo
   testo libero di STEP 7.1 — tasto+modificatori, Escape annulla).
5. Pagina "Shortcuts" dedicata (sposta lì la cattura PTT, mirror della struttura dell'originale).
6. Margine del jitter buffer di ricezione, configurabile.
7. Preset qualità/latenza voce (Low/Balanced/Ultra/Custom + "Allow low delay mode") — pacchettizzazione
   Opus variabile (10-60ms) lato invio, **non applicabile a caldo** (limite reale di `librumble`,
   `VoiceSession` non espone il proprio `Encoder` — deviazione dichiarata, non un bug).
8. VU-meter/VAD live (recuperato dopo il fallimento di connessione, vedi sopra).
9. Selezione backend audio cross-platform (`cpal` host), niente JACK.
10. Test di loopback locale ("echo test") con perdita/ritardo pacchetto simulati, indipendente dalla
    connessione, riusa `audio::jitter::JitterBuffer` per il riordino invece di reimplementarlo.
11. Wizard di setup audio forzato al primo avvio (`ui::audio_wizard`, quattro schermate: Welcome,
    Devices, Test, Done — riusa i componenti di device-selection/loopback/VU-meter già costruiti sopra).

## Copertura test

315 test totali (da 244 all'inizio di questo step) — verificato in modo indipendente da questa sessione
(non solo dal self-report degli agenti): `cargo test -p rumble --all-targets` → 315 passed, `cargo clippy
-p rumble --all-targets` → solo il warning preesistente su `chat::model::CodeBlock` (non toccato, come da
istruzioni esplicite a ogni agente). Ogni singolo bullet in PLAN.md dichiara onestamente cosa resta non
testato e perché (quasi sempre: superficie `gpui`/`cpal` reale, stesso esonero già stabilito dal progetto).

## Correzione post-hoc di coerenza (questa sessione, dopo il completamento della pipeline)

La descrizione di STEP 9 in PLAN.md menzionava ancora "selezione dispositivi audio" e "scorciatoie
locali" come proprio scope originale — entrambe ora coperte da STEP 7.1/7.2. Aggiornata la voce di
STEP 9 per non farle ripetere, lasciando aperto solo un eventuale framework generale di scorciatoie per
azioni diverse da PTT (mute/deafen), preferenze UI, formato/percorso config per-OS.

## Nota sulla numerazione dei commit

I singoli agenti hanno etichettato i propri commit "STEP 7.2" per la maggior parte, ma due (preset
qualità/latenza, selezione backend) si sono auto-assegnati "STEP 7.3"/"STEP 7.4" nel messaggio di commit,
valutando probabilmente il proprio lavoro abbastanza sostanzioso da meritare un proprio numero — mentre
PLAN.md li documenta comunque tutti come bullet dentro un'unica sezione "STEP 7.2". Incoerenza cosmetica
solo nei messaggi di commit (mai riscritta la cronologia git per non violare la convenzione "mai amend/
rebase su commit di altri agenti nella stessa sessione"), non nel contenuto o nella documentazione.

## Note aperte per STEP successivi

- STEP 8 (server list & preferiti) resta il prossimo passo naturale — non toccato da questo step,
  identità/dispositivi audio/DSP ora hanno tutti una UI reale su cui STEP 8 può appoggiarsi (dropdown
  identità nel form "aggiungi preferito").
- Limite noto e documentato inline (non risolto): `KeyCombo` con modificatori può restare "agganciato"
  se l'utente rilascia il modificatore prima del tasto principale durante il PTT — il caso senza
  modificatori (il default) non ne soffre.
- Bitrate/preset qualità voce si applicano solo alla connessione successiva, mai a caldo — limite reale
  di `librumble` (nessun accessor sull'`Encoder` interno di `VoiceSession`), non rumble.
