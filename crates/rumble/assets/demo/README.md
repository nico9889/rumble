# Demo voice

`directions.ogg` is what "Try it" in the "Positional audio" settings plays (`src/audio/demo.rs`): "I'm in front of you." "Now I'm on your
right." "Now I'm behind you." "And now I'm on your left." Each sentence starts at a multiple of 2.25 seconds, and the program places
it where it says.

No person spoke it: it was made with the voice `af_heart` of [Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M) 1.0, a model for speech
under the Apache License 2.0.
