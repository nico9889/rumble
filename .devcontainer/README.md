# Devcontainer per `rumble`

Ambiente di build riproducibile per `rumble`, pensato per **Podman**
(rootless) così da non richiedere l'installazione di librerie di sviluppo
(`libxkbcommon-devel`, `libwayland-dev`, ecc. — vedi
`STEP_1_scaffolding_e_prima_finestra.md`) sul sistema host.

## Perché monta la cartella padre

`crates/rumble/Cargo.toml` dipende da `librumble` tramite una dipendenza git fissata a un `rev`
(`https://github.com/Mello-Bot/librumble`). Per lo sviluppo affiancato con un checkout locale di `librumble`
(un repository Git **fratello** di `rumble/`, non un suo sottomodulo), `workspaceMount` monta l'intera
cartella padre di `rumble/` su `/workspace`, con `workspaceFolder` puntato su `/workspace/rumble`, così
il path `../librumble` risolve esattamente come sull'host.

Per usare il checkout locale crea, in `rumble/`, un file **non versionato** `.cargo/config.toml`
(già in `.gitignore`):

```toml
[patch."https://github.com/Mello-Bot/librumble"]
mumble-client = { path = "../librumble/crates/mumble-client" }
```

Senza questo file Cargo scarica `librumble` dal `rev` indicato in `crates/rumble/Cargo.toml`.

## Uso da riga di comando (senza VS Code)

```sh
# dalla cartella rumble/
devcontainer up --docker-path podman --workspace-folder .
devcontainer exec --docker-path podman --workspace-folder . -- cargo build
devcontainer exec --docker-path podman --workspace-folder . -- cargo test
devcontainer exec --docker-path podman --workspace-folder . -- cargo run
```

Se manca il CLI: `npx --yes @devcontainers/cli up --docker-path podman
--workspace-folder .` (nessuna installazione globale richiesta).

In VS Code / editor con supporto Dev Containers, impostare
`dev.containers.dockerPath` a `podman` (o l'equivalente dell'editor in uso)
perché il file `devcontainer.json` non specifica un engine — è agnostico
per spec, la scelta Podman è esterna al file.

## GPU/audio: passthrough opzionale

Il container monta `$XDG_RUNTIME_DIR` (socket Wayland, PipeWire/Pulse) e
passa `/dev/dri` con `--device=/dev/dri`, così `cargo run` può aprire una
finestra reale e produrre audio usando la sessione grafica dell'host — non
serve un server X/Wayland virtuale.

**Nota GPU note-worthy**: su hardware AMD molto recente, il Mesa di Debian
bookworm può non riconoscere ancora il chip (`ERROR_INITIALIZATION_FAILED`,
log `amdgpu: unknown (family_id, chip_external_rev)`). Se capita, fallback
software (più lento, ma funzionante — utile solo per verificare che l'app
si avvii, non per test di performance):

```sh
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json cargo run
```

Se il problema persiste, aggiornare l'immagine base del `Dockerfile` a una
distro con Mesa più recente.

## UID/GID e `--userns=keep-id`

L'immagine crea un utente `rumble` con UID/GID passati come build arg
(default 1000). `--userns=keep-id` (flag Podman, non supportato da Docker)
mappa l'UID del container su quello dell'host, così i file creati dentro
il container (es. `Cargo.lock`, `target/`) restano posseduti dall'utente
host invece che da root — se il tuo utente host non ha UID/GID 1000,
sovrascrivi i build args in `devcontainer.json`.

## Target dir separata per confronti manuali

Se costruisci sia su host sia in container nello stesso checkout, usa
`CARGO_TARGET_DIR` diversi (es. `/tmp/container-target` in container) per
non mischiare artefatti compilati con toolchain/glibc diversi.
