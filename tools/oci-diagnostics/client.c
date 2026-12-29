#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <wchar.h>
#include "lifecycle-test.h"
int wmain(int argc,wchar_t **argv) {
    if(argc!=3) return 2;
    HMODULE dll=LoadLibraryW(argv[1]);
    if (!dll) {printf("FAIL load %lu\n",GetLastError());return 3;}
    int count=0;
    if(!wcscmp(argv[2],L"lifecycle")){
        if(lifecycle_test(dll)) return 43;
        count=12;
    } else if(!wcscmp(argv[2],L"session")){
        if(session_test(dll)) return 41;
        count=9;
    } else if(!wcscmp(argv[2],L"regression")){
        if(regression_test(dll)) return 42;
        count=5;
    } else if(!wcscmp(argv[2],L"login")){
        if(login(dll)) return 40;
        count=5;
    } else if(!wcscmp(argv[2],L"replay")){
        FILE *in=fopen("requests.txt","r");
        if(!in) return 7;
        char line[144];
        while (fgets(line,sizeof(line),in)){
            line[strcspn(line,"\r\n")]=0;
            size_t len=strlen(line);
            if(!len || len>128) return 11;
            LPCSTR key=line;
            if(line[0]=='#'){
                if(len<2 || len>6 || strspn(line+1,"0123456789")!=len-1) return 12;
                unsigned long ordinal=strtoul(line+1,NULL,10);
                if(ordinal>65535 || !ordinal) return 13;
                key=MAKEINTRESOURCEA(ordinal);
            } else if(strspn(line,"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_$@?")!=len) return 14;
            SetLastError(0);
            FARPROC result=GetProcAddress(dll,key);
            DWORD err=result ? 0 : GetLastError();
            printf("REPLAY %s %s %lu\n",result ? "FOUND" : "NULL",line,err);
            ++count;
        }
        if(ferror(in)) return 15;
        fclose(in);
    } else if(!wcscmp(argv[2],L"all")){
        FILE *in=fopen("functions.txt","r");
        if(!in) return 7;
        char line[1024];
        while (fgets(line,sizeof(line),in)) {
            if (*line=='#') continue;
            for(char *n=strtok(line," \t\r\n");n;n=strtok(NULL," \t\r\n")){
                if(!GetProcAddress(dll,n)){printf("FAIL %s %lu\n",n,GetLastError());return 4;}
                count++;
            }
        }
        fclose(in);
    } else if(!wcscmp(argv[2],L"query")||!wcscmp(argv[2],L"call")) {
        if(!GetProcAddress(dll,"OCIAttrGet")) return 5;
        if(!GetProcAddress(dll,"OCIAttrGet")) return 5;
        FARPROC fn=GetProcAddress(dll,"OCIHandleAlloc");
        if(!fn) return 6;
        if(!wcscmp(argv[2],L"call")){
            typedef int (__cdecl *fn_t)(const void *,void **,uint32_t,size_t,void **);
            fn_t alloc;
            memcpy(&alloc,&fn,sizeof(fn));
            if(alloc(NULL,NULL,0,0,NULL)!=-2) return 9;
        }
        count=2;
    }
    if(GetProcAddress(dll,"OCI_Not_A_Function")) return 8;
    if (!FreeLibrary(dll)) return 10;
    printf("PASS child PID %lu | resolved %d\n",GetCurrentProcessId(),count);
    return 0;
}
