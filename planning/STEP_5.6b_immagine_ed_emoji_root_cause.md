# STEP 5.6b — Immagini/emoji invisibili: causa reale trovata (in due parti separate)

Stato: **immagine risolta con fix + test di regressione; emoji causata da un limite noto di `gpui`
upstream, non risolvibile in `rumble`**.

Seguito diretto di STEP 5.6 (nota aperta): l'utente ha fornito `debug.log`, catturato con
`RUST_LOG=debug` inviando un messaggio reale con immagine ed emoji dal client originale contro
il server di test reale. La riga `incoming text message` (aggiunta in STEP 5.6) ha reso possibile vedere
l'HTML *esatto* così come arriva sul filo, invece di continuare a testare ipotesi su stringhe
ricostruite a mano.

## Immagine — causa reale, confermata empiricamente

L'HTML catturato: `<img src=data:image/webp;base64,UklGRr4D...` — **`src` non è tra virgolette**.
Il client originale (`Log::imageToImg`, `mumble/src/mumble/Log.cpp:609`) genera sempre
`src=\"data:...\"` (tra virgolette) — il bot che manda questo messaggio ("Mello") non è il client
originale e non le usa.

Verificato con un test diretto (poi convertito in test di regressione): con `src` non tra virgolette,
`scraper`/`html5ever` (parser HTML5 conforme allo standard, a differenza del molto più permissivo
`QTextDocument::setHtml` di Qt) assorbe lo slash di self-closing (`/>`)  dentro il valore
dell'attributo stesso — nello stato del tokenizer "attribute value (unquoted)" solo whitespace o `>`
terminano il valore, `/` non ha alcun significato speciale. Risultato: il payload base64 catturato da
`el.attr("src")` è **un carattere `/` più lungo** del vero payload, la lunghezza non è più multipla di
4 e la decodifica base64 fallisce silenziosamente — l'immagine spariva del tutto, senza errori.

Fix in `chat::sanitize::decode_data_image`: se la decodifica normale fallisce, si ritenta con
eventuali `/` finali rimossi dal payload — **solo come fallback**, mai incondizionatamente (un payload
già valido può legittimamente terminare con `/`, un carattere base64 ordinario; un test dedicato
verifica che quel caso non venga corrotto dal fallback). 2 nuovi test di regressione (uno riproduce
esattamente il bug del bot, l'altro verifica che un payload legittimo terminante in `/` non venga
toccato).

## Emoji — causa reale, ma non risolvibile in `rumble`

`debug.log` mostra, per il testo CJK ("【犀羅】..."), una risoluzione font riuscita e loggata
esplicitamente da `cosmic_text::font::fallback`: `"Failed to find preset fallback for [Han]
locale 'it-IT', used 'Droid Sans Fallback'"`. Per l'emoji 👋, **nessuna riga equivalente di successo
compare mai** — solo una manciata di tentativi falliti (`FreeSans`, `DejaVu Sans Mono`, `FreeMono`,
`Noto Sans Symbols2`) e poi silenzio.

Causa isolata leggendo il sorgente vendorizzato di `gpui` (non ipotizzata): `gpui`'s
`platform/linux/text_system.rs:424-427` contiene un workaround esplicito, commentato dagli stessi
autori di `gpui`:
```rust
// HACK: Prevent crash caused by variation selectors.
if glyph.glyph_id == 3 && is_emoji {
    continue;
}
```
Quando un glifo risolve all'id 3 in un font riconosciuto come "NotoColorEmoji"
(`check_is_known_emoji_font`, stessa riga), `gpui` lo scarta silenziosamente per evitare un crash
legato ai selettori di variazione (`U+FE0F` e simili). Su questo sistema, evidentemente, questo
workaround scarta anche glifi emoji reali (non solo il selettore di variazione), rendendoli invisibili
senza alcun errore o log di fallimento — coerente al 100% con quanto osservato.

**Questo è un limite/bug di `gpui` stesso (upstream), non qualcosa che si possa correggere nel codice
di `rumble`.** `gpui` è pinnato a `=0.2.2` in `Cargo.toml` — non è stato verificato se versioni più
recenti risolvano questo caso specifico (aggiornare la dipendenza è una decisione a parte, non presa
in questo STEP).

## Copertura test

`cargo test --package rumble`: **166 test**, tutti passanti (+2 rispetto a STEP 5.6: i due nuovi test
di regressione sul bug dell'attributo non quotato). `cargo clippy`: nessun nuovo warning. `cargo build`:
pulito.

## Nota collaterale: `ServerConfig` ora decodificato da `librumble`

Nel frattempo l'utente ha aggiornato `librumble` (in parallelo) per decodificare l'intero catalogo di
messaggi, incluso `ServerConfig` — quanto pianificato in STEP 5.7. Lato `rumble`: `net::bridge.rs`
inoltra `Message::ServerConfig` come nuovo `NetEvent::ServerConfig`, con un `tracing::debug!` su
`allow_html` al punto di ricezione (sufficiente per la diagnosi corrente — l'ipotesi "il server non
permette HTML" è comunque esclusa: il messaggio con l'immagine è arrivato per intero, il problema era
solo nel parsing). Tutti gli altri nuovi tipi di messaggio (`UdpTunnel`, `BanList`, `Acl`, ecc.) restano
per ora ignorati (nessun consumatore ancora) — **STEP 5.7 nel piano è quindi considerato completato**
per lo scope minimo che serviva a questa diagnosi; i campi rimanenti di `ServerConfig`
(`message_length`, `max_users`, ecc.) restano una nota aperta per quando serviranno davvero.

## Note aperte per gli step successivi

- Verificare se una versione più recente di `gpui` risolve il problema del glifo emoji scartato —
  richiede una decisione separata sull'aggiornamento della dipendenza (pinnata a `=0.2.2`).
- Se il problema persiste, valutare se segnalarlo upstream al progetto `gpui`.
- Campi `ServerConfig` oltre `allow_html` (message_length, image_message_length, max_users,
  recording_allowed, max_bandwidth) non ancora modellati/usati.
