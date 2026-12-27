// Compiles the shaders of gpui_renderer_d3d11 as its build script does with fxc.exe, which Linux does not have.
// Used by scripts/build-windows.sh, under Wine:
//   compile_shaders.exe <D3DCompiler dll> <shaders.hlsl> <existing folder for the .cso files>
// The names follow SHADER_MODULES and SHADER_STAGES in the build.rs of that crate, which fails if a file is missing.
#define COBJMACROS
#include <windows.h>
#include <d3dcompiler.h>
#include <stdio.h>

static const char *MODULES[] = {"quad",      "opaque_quad",       "shadow",           "path_tile",
                                "underline", "monochrome_sprite", "subpixel_sprite", "polychrome_sprite"};
static const char *STAGES[][3] = {{"vertex", "vs", "vs_4_1"}, {"fragment", "ps", "ps_4_1"}};

int main(int argc, char **argv) {
    if (argc != 4) {
        fprintf(stderr, "usage: compile_shaders <dll> <shaders.hlsl> <folder>\n");
        return 2;
    }
    HMODULE library = LoadLibraryA(argv[1]);
    pD3DCompile compile = library ? (pD3DCompile)(void *)GetProcAddress(library, "D3DCompile") : NULL;
    if (!compile) {
        fprintf(stderr, "no D3DCompile in %s\n", argv[1]);
        return 1;
    }

    static char source[1 << 20];
    FILE *file = fopen(argv[2], "rb");
    if (!file) {
        fprintf(stderr, "cannot read %s\n", argv[2]);
        return 1;
    }
    size_t length = fread(source, 1, sizeof source, file);
    fclose(file);
    if (length == sizeof source) {
        fprintf(stderr, "%s is too large\n", argv[2]);
        return 1;
    }

    for (size_t m = 0; m < sizeof MODULES / sizeof *MODULES; m++) {
        for (size_t s = 0; s < sizeof STAGES / sizeof *STAGES; s++) {
            char entry[64], path[MAX_PATH];
            snprintf(entry, sizeof entry, "%s_%s", MODULES[m], STAGES[s][0]);
            snprintf(path, sizeof path, "%s/%s_%s.cso", argv[3], MODULES[m], STAGES[s][1]);

            ID3DBlob *code = NULL, *messages = NULL;
            HRESULT result = compile(source, length, "shaders.hlsl", NULL, NULL, entry, STAGES[s][2],
                                     D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &messages);
            if (FAILED(result)) {
                fprintf(stderr, "%s: error %08lx\n%s\n", entry, (unsigned long)result,
                        messages ? (char *)ID3D10Blob_GetBufferPointer(messages) : "");
                return 1;
            }
            size_t size = ID3D10Blob_GetBufferSize(code);
            FILE *out = fopen(path, "wb");
            if (!out || fwrite(ID3D10Blob_GetBufferPointer(code), 1, size, out) != size || fclose(out) != 0) {
                fprintf(stderr, "cannot write %s\n", path);
                return 1;
            }
        }
    }
    return 0;
}
