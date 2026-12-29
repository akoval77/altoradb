// Known hits, repeated hits, a missing entry and an ordinal on an owned DLL.
#include <windows.h>
#include <wchar.h>
static DWORD WINAPI worker(void *module) {
    return !GetProcAddress((HMODULE)module,"OCIAttrGet") ||
           !!GetProcAddress((HMODULE)module,"OCIUnlistedTest");
}
int wmain(void) {
    wchar_t path[2048];
    DWORD n=GetModuleFileNameW(NULL,path,ARRAYSIZE(path));
    if (!n || n+32>=ARRAYSIZE(path)) return 1;
    wchar_t *leaf=wcsrchr(path,L'\\');
    if (!leaf) return 2;
    wcscpy(leaf+1,L"altora_oci_probe.dll");
    HMODULE mod=LoadLibraryW(path);
    if (!mod) return 3;
    if (GetProcAddress(GetModuleHandleW(L"kernel32.dll"),"OCIUnrelated")) return 4;
    if (!GetProcAddress(mod,"OCIAttrGet") || !GetProcAddress(mod,"OCIAttrGet") ||
        GetProcAddress(mod,"OCIUnlistedTest") || GetProcAddress(mod,MAKEINTRESOURCEA(65534))) return 5;
    HANDLE h=CreateThread(NULL,0,worker,mod,0,NULL);
    DWORD rc=1;
    if (!h || WaitForSingleObject(h,15000)!=WAIT_OBJECT_0 || !GetExitCodeThread(h,&rc)) return 6;
    CloseHandle(h);
    if (rc || !FreeLibrary(mod)) return 7;
    mod=LoadLibraryW(path);
    if (!mod || !GetProcAddress(mod,"OCIEnvCreate") || !GetProcAddress(mod,"olog") ||
        GetProcAddress(mod,"OCIStmtGetNextResult")) return 8;
    return FreeLibrary(mod) ? 0 : 9;
}
