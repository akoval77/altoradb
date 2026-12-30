// Stand-in for the host application, only used by exercise.ps1 under Wine.
#include <windows.h>
#include <wchar.h>
#include <stdint.h>
#include <string.h>
#include <stdio.h>
#include "session-test.h"
int wmain(int argc,wchar_t **argv) {
    if (argc!=6 || wcsncmp(argv[4],L"Registry=AltoraP0",17) ||
        !wcsstr(argv[5],L"\\Preferences")) return 4;
    wchar_t file[2048],state[64];
    if (!GetEnvironmentVariableW(L"TEST_IMAGE",file,2048) ||
        !GetEnvironmentVariableW(L"TEST_CASE",state,64)) return 5;
    HMODULE lib = LoadLibraryW(file);
    if (!lib) return 1;
    if (!wcscmp(state,L"session")) {
        if (session_test(lib)) return 36;
        SetEnvironmentVariableW(L"ALTORA_OCI_LOCAL_ATTACH",NULL);
        if (regression_test(lib)) return 38;
        return FreeLibrary(lib) ? 0 : 37;
    }
    if (!wcscmp(state,L"baseline")) {
        FILE *in=fopen("oracle11g.txt","r");
        char status[16], name[128];
        LookupJournal journal={fopen("fixture.log","w"),0};
        if (!in || !journal.stream) return 30;
        while (fscanf(in,"%15s %127s",status,name)==2) {
            if (!!resolve_entry(lib,name,&journal) != !strcmp(status,"FOUND")) return 31;
        }
        if (ferror(in) || fclose(in) || journal.count!=173) return 32;
        if (login_logged(lib,&journal)) return 33;
        if (ferror(journal.stream) || fclose(journal.stream) || journal.count!=178) return 34;
        FreeLibrary(lib);
        return 0;
    }
    if (!wcscmp(state,L"stop")) {
        FARPROC fp=GetProcAddress(lib,"OCIPStreamFromXMLType");
        void (__cdecl *stop)(void);
        memcpy(&stop,&fp,sizeof(stop));
        if (stop) stop();
        return 35;
    }
    if(wcscmp(state,L"empty") && !GetProcAddress(lib,"OCIAttrGet")) return 2;
    if (!wcscmp(state,L"compare")) {
        if (!GetProcAddress(lib,"OCIAttrGet")) return 7;
        if (GetProcAddress(lib,"OCINotOnEither")) return 8;
        if (GetProcAddress(lib,"OCIUnknown_OrdinalName")) return 9;
        if (GetProcAddress(lib, MAKEINTRESOURCEA(65534))) return 10;
        if (GetProcAddress(lib,"OCITestMissing") &&
            !GetProcAddress(lib,"OCITestAfterStop")) return 11;
        if (wcsstr(file,L"\\oci.dll")) {
            FARPROC entry=GetProcAddress(lib,"OCIFixtureInternal");
            void (__cdecl *invoke)(void);
            if(!entry) return 12;
            memcpy(&invoke,&entry,sizeof(invoke));
            invoke();
        }
    }
    if (!wcscmp(state,L"call")) {
        typedef int (__cdecl *create_fn)(void **,uint32_t,void*,void*,void*,void*,size_t,void**);
        FARPROC fp=GetProcAddress(lib,"OCIEnvCreate");
        create_fn fn;
        memcpy(&fn,&fp,sizeof(fn));
        if (!fn || fn(NULL,0,NULL,NULL,NULL,NULL,0,NULL)!=-1) return 3;
    } else if(!wcscmp(state,L"unknown") && GetProcAddress(lib,"OCIUnknownTest")) return 6;
    FreeLibrary(lib);
    return 0;
}
