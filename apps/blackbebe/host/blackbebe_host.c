#include <windows.h>
#include <string.h>

#define HOST_BYTES (64 * 1024)
__declspec(thread) __declspec(align(64)) unsigned char bb_tls_block[HOST_BYTES];
extern ULONG _tls_index;

static const unsigned char *g_template;
static SIZE_T g_template_len;
static SIZE_T g_zero_fill;
static PIMAGE_TLS_CALLBACK *g_callbacks;
static SIZE_T g_callback_count;
static void *g_image_base;
static volatile LONG g_installed;

static unsigned char *block_start(void) {
    void **array = (void **)__readgsqword(0x58);
    return (unsigned char *)array[_tls_index];
}

static void fill(void) {
    unsigned char *b = block_start();
    memcpy(b, g_template, g_template_len);
    memset(b + g_template_len, 0, g_zero_fill);
}

static void call(DWORD reason) {
    for (SIZE_T i = 0; i < g_callback_count; i++) g_callbacks[i](g_image_base, reason, NULL);
}

__declspec(dllexport) ULONG bb_tls_index(void) { return _tls_index; }
__declspec(dllexport) SIZE_T bb_tls_capacity(void) { return (SIZE_T)(bb_tls_block + HOST_BYTES - block_start()); }

__declspec(dllexport) BOOL bb_tls_install(const unsigned char *template_, SIZE_T len, SIZE_T zero_fill,
                                          PIMAGE_TLS_CALLBACK *callbacks, SIZE_T count, void *image_base) {
    if (len + zero_fill > bb_tls_capacity()) return FALSE;
    g_template = template_;
    g_template_len = len;
    g_zero_fill = zero_fill;
    g_callbacks = callbacks;
    g_callback_count = count;
    g_image_base = image_base;
    fill();
    InterlockedExchange(&g_installed, 1);
    return TRUE;
}

static void NTAPI on_thread(PVOID module, DWORD reason, PVOID reserved) {
    (void)module;
    (void)reserved;
    if (!g_installed) return;
    if (reason == DLL_THREAD_ATTACH) {
        fill();
        call(DLL_THREAD_ATTACH);
    } else if (reason == DLL_THREAD_DETACH) {
        call(DLL_THREAD_DETACH);
    }
}
#pragma comment(linker, "/INCLUDE:_tls_used")
#pragma comment(linker, "/INCLUDE:bb_tls_callback")
#pragma const_seg(".CRT$XLB")
extern const PIMAGE_TLS_CALLBACK bb_tls_callback;
const PIMAGE_TLS_CALLBACK bb_tls_callback = on_thread;
#pragma const_seg()

typedef int (*RunFn)(void);

int wmain(void) {
    if (_tls_index != 0) return 90;
    wchar_t path[MAX_PATH];
    DWORD n = GetModuleFileNameW(NULL, path, MAX_PATH);
    while (n > 0 && path[n - 1] != L'\\') n--;
    path[n] = 0;
    wcscat_s(path, MAX_PATH, L"blackbebe_core.dll");
    HMODULE core = LoadLibraryW(path);
    if (!core) return 91;
    RunFn run = (RunFn)GetProcAddress(core, "blackbebe_run");
    if (!run) return 92;
    return run();
}
