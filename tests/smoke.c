// Independent Win32 C caller. Never look up the real Oracle client.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <wchar.h>

_Static_assert(sizeof(void *) == 4, "Win32 only");

typedef void *(__cdecl *alloc_fn)(void *, size_t);
typedef void *(__cdecl *realloc_fn)(void *, void *, size_t);
typedef void (__cdecl *free_fn)(void *, void *);
typedef void (__cdecl *version_fn)(int32_t *, int32_t *, int32_t *, int32_t *, int32_t *);
typedef int32_t (__cdecl *initialize_fn)(uint32_t, void *, alloc_fn, realloc_fn, free_fn);
typedef int32_t (__cdecl *init_fn)(void **, uint32_t, size_t, void **);
typedef int32_t (__cdecl *create_fn)(void **, uint32_t, void *, alloc_fn, realloc_fn,
                                     free_fn, size_t, void **);
typedef int32_t (__cdecl *nls_fn)(void **, uint32_t, void *, alloc_fn, realloc_fn,
                                 free_fn, size_t, void **, uint16_t, uint16_t);

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "FAIL %s\n", #expr); return 1; } } while (0)
#define RESOLVE(type, name) \
    type name; do { \
        FARPROC fp = GetProcAddress(dll, #name); \
        CHECK(fp != NULL); \
        memcpy(&name, &fp, sizeof(name)); \
    } while (0)

static int callbacks;
static void *__cdecl on_alloc(void *ctx, size_t bytes) {
    (void)ctx;
    (void)bytes;
    ++callbacks;
    return NULL;
}

int main(void) {
    wchar_t path[32768];
    const wchar_t file[] = L"altora_oci_probe.dll";
    DWORD len = GetModuleFileNameW(NULL, path, ARRAYSIZE(path));
    CHECK(len && len < ARRAYSIZE(path));
    wchar_t *slash = wcsrchr(path, L'\\');
    CHECK(slash && (size_t)(slash + 1 - path) + ARRAYSIZE(file) <= ARRAYSIZE(path));
    memcpy(slash + 1, file, sizeof(file));
    HMODULE dll = LoadLibraryExW(path, NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!dll) {
        fprintf(stderr, "FAIL loading altora_oci_probe.dll (Win32 error %lu)\n", GetLastError());
        return 1;
    }

    RESOLVE(version_fn, OCIClientVersion);
    RESOLVE(initialize_fn, OCIInitialize);
    RESOLVE(init_fn, OCIEnvInit);
    RESOLVE(create_fn, OCIEnvCreate);
    RESOLVE(nls_fn, OCIEnvNlsCreate);

    int32_t a = -1, b = -1, c = -1, d = -1, e = -1;
    OCIClientVersion(&a, &b, &c, &d, &e);
    CHECK(a == 0 && b == 1 && c == 0 && d == 0 && e == 0);
    CHECK(OCIInitialize(0, NULL, on_alloc, NULL, NULL) == -1);
    void *env = &a, *user = &b;
    CHECK(OCIEnvInit(&env, 0, 1, &user) == -1);
    CHECK(!env && !user);
    env = user = &a;
    CHECK(OCIEnvCreate(&env, 0, NULL, on_alloc, NULL, NULL, 1, &user) == -1);
    CHECK(!env && !user);
    env = user = &a;
    CHECK(OCIEnvNlsCreate(&env, 0, NULL, on_alloc, NULL, NULL, 1, &user, 873, 2000) == -1);
    CHECK(!env && !user && callbacks == 0);
    CHECK(FreeLibrary(dll));
    printf("PASS AltoraDB OCI P0 x86 | PID %lu | 5 exports | initialization refused as expected\n",
           GetCurrentProcessId());
    return 0;
}
