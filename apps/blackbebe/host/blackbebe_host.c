#include <windows.h>
#include <string.h>
#include <stdio.h>
#include <wchar.h>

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

static void write_error(const wchar_t *text) {
    HANDLE err = GetStdHandle(STD_ERROR_HANDLE);
    DWORD mode, written;
    DWORD len = (DWORD)wcslen(text);
    if (err == NULL || err == INVALID_HANDLE_VALUE) return;
    if (GetConsoleMode(err, &mode)) {
        while (len > 0) {
            if (!WriteConsoleW(err, text, len, &written, NULL) || written == 0) return;
            text += written;
            len -= written;
        }
    } else {
        // All callers pass short literals, MAX_PATH paths, or a 1024-character message.
        char utf8[4096];
        int bytes = WideCharToMultiByte(CP_UTF8, 0, text, (int)len, utf8, sizeof(utf8), NULL, NULL);
        if (bytes <= 0) return;
        const char *at = utf8;
        while (bytes > 0) {
            if (!WriteFile(err, at, (DWORD)bytes, &written, NULL) || written == 0) return;
            at += written;
            bytes -= (int)written;
        }
    }
}

static void report_error(const wchar_t *operation, const wchar_t *path, DWORD error) {
    wchar_t message[1024];
    wchar_t code[64];
    // Ignore inserts: system messages may require arguments we do not have.
    DWORD n = FormatMessageW(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
                             NULL, error, MAKELANGID(LANG_ENGLISH, SUBLANG_ENGLISH_US), message, 1024, NULL);
    while (n > 0 && (message[n - 1] == L'\r' || message[n - 1] == L'\n')) message[--n] = 0;
    write_error(L"Blackbebe: ");
    write_error(operation);
    write_error(L"\r\n");
    if (path != NULL) {
        write_error(L"Path: ");
        write_error(path);
        write_error(L"\r\n");
    }
    swprintf_s(code, 64, L"Windows error %lu: ", error);
    write_error(code);
    write_error(n > 0 ? message : L"No system error description is available.");
    write_error(L"\r\n");
}

int wmain(void) {
    if (_tls_index != 0) {
        write_error(L"Blackbebe: launcher TLS index must be zero.\r\n");
        return 90;
    }
    wchar_t path[MAX_PATH];
    DWORD n = GetModuleFileNameW(NULL, path, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) {
        DWORD error = GetLastError();
        report_error(L"Failed to determine the launcher path", NULL, error);
        return 91;
    }
    while (n > 0 && path[n - 1] != L'\\') n--;
    path[n] = 0;
    const wchar_t core_name[] = L"blackbebe_core.dll";
    if (n + sizeof(core_name) / sizeof(core_name[0]) > MAX_PATH) {
        report_error(L"Core DLL path exceeds the launcher path buffer", path, ERROR_INSUFFICIENT_BUFFER);
        return 91;
    }
    memcpy(path + n, core_name, sizeof(core_name));
    HMODULE core = LoadLibraryW(path);
    if (!core) {
        DWORD error = GetLastError();
        report_error(L"Failed to load blackbebe_core.dll (the DLL or a dependency could not be loaded)", path, error);
        return 91;
    }
    RunFn run = (RunFn)GetProcAddress(core, "blackbebe_run");
    if (!run) {
        DWORD error = GetLastError();
        report_error(L"Failed to find export blackbebe_run", path, error);
        return 92;
    }
    return run();
}
