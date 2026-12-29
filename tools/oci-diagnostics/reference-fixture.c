#include <windows.h>
// Test-only synthetic control module. Not included in Windows packages.
__declspec(dllexport) int __cdecl OCIAttrGet(void) {return -1;}
__declspec(dllexport) int __cdecl OCIEnvCreate(void) {return -1;}
__declspec(dllexport) int __cdecl OCITestMissing(void) {return -1;}
__declspec(dllexport) int __cdecl OCITestAfterStop(void) {return -1;}

__declspec(dllexport) void __cdecl OCIFixtureInternal(void) {
    FARPROC fn = GetProcAddress(GetModuleHandleW(L"oci.dll"),"OCIOnlyFromDll");
    if(fn) ExitProcess(99);
}
