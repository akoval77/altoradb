// Exercise diagnostics through the DLL's public ABI, including untrusted replies.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"
#include "local-blocks.h"

static int rejected(Api a,Sql q,P stmt,P err,const char *sql,const char *expected) {
    EXPECT(q.prepare(stmt,err,(const unsigned char *)sql,strlen(sql),1,0)==-1);
    I code=0;
    unsigned char message[128];
    EXPECT(!a.get(err,1,NULL,&code,message,sizeof(message),2) && code==7);
    char text[128];
    snprintf(text,sizeof(text),"ALT-00007: Query failed. %s",expected);
    EXPECT(!strcmp((char *)message,text));
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==3);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    Api a;
    SessionApi s;
    Sql q;
    LoginHandles h={0};
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!prepare_login(a,&h));
    P stmt=NULL,def=NULL;
    I value=8359291;
    const unsigned char sql[]="select 1 as PRIVATE_FIXTURE from dual";
    EXPECT(!a.alloc(h.env,&stmt,4,0,NULL));
    if (!wcscmp(argv[2],L"local")) {
        EXPECT(q.prepare(stmt,h.error,sql,sizeof(sql)-1,1,0)==-1);
        EXPECT(q.define(stmt,&def,h.error,1,&value,4,3,NULL,NULL,NULL,0)==-1);
        EXPECT(q.execute(h.svc,stmt,h.error,7,19,sql,&value,UINT32_MAX)==-1);
    } else {
        char name[]="altora";
        EXPECT(!a.attach(h.server,h.error,local_target,TARGET_BYTES,0));
        EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
        EXPECT(!s.set(h.session,9,name,6,22,h.error));
        EXPECT(!s.begin(h.svc,h.error,h.session,1,0));
        if (!wcscmp(argv[2],L"peer")) {
            const char *cases[]={"REJECTED","PROTOCOL","PROTOCOL","TRANSPORT"};
            for (unsigned i=0;i<ARRAYSIZE(cases);i++) {
                // The first rejection is recoverable. A malformed frame poisons this login.
                if (i>=2) {
                    EXPECT(!q.end(h.svc,h.error,h.session,0));
                    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));
                }
                EXPECT(!rejected(a,q,stmt,h.error,(const char *)sql,cases[i]));
            }
        } else {
            const WCHAR *name=L"Local\\AltoraBlock0123456789abcdefabcdef0123456789";
            HANDLE section=CreateFileMappingW(INVALID_HANDLE_VALUE,NULL,PAGE_READWRITE,0,sizeof(LocalBlocks),name);
            EXPECT(section && GetLastError()!=ERROR_ALREADY_EXISTS);
            LocalBlocks *map=MapViewOfFile(section,FILE_MAP_ALL_ACCESS,0,0,sizeof(*map));
            EXPECT(map && SetEnvironmentVariableW(L"ALTORA_OCI_BLOCK_MAP",name));
            map->magic=BLOCK_MAGIC;
            map->pid=GetCurrentProcessId();
            EXPECT(!rejected(a,q,stmt,h.error,"select )","SYNTAX [stmt=1]"));
            EXPECT(!rejected(a,q,stmt,h.error,"select 1 from PRIVATE_FIXTURE","EXPECTED_DUAL"));
            EXPECT(!rejected(a,q,stmt,h.error,"select PRIVATE_FIXTURE from dual","UNKNOWN_NAME"));
            EXPECT(q.prepare(stmt,h.error,sql,sizeof(sql)-1,1,1)==-1);
            EXPECT(!q.prepare(stmt,h.error,sql,sizeof(sql)-1,1,0));
            EXPECT(a.get(h.error,1,NULL,NULL,NULL,0,2)==100);
            EXPECT(q.define(stmt,NULL,h.error,1,&value,4,3,NULL,NULL,NULL,0)==-1);
            EXPECT(q.define(stmt,&def,h.error,2,&value,4,3,NULL,NULL,NULL,0)==-1);
            EXPECT(q.define(stmt,&def,h.error,1,NULL,4,3,NULL,NULL,NULL,0)==-1);
            EXPECT(q.define(stmt,&def,h.error,1,&value,4,3,NULL,NULL,NULL,UINT32_MAX)==-1);
            EXPECT(q.define(stmt,&def,h.error,1,&value,4,UINT16_MAX,NULL,NULL,NULL,0)==-1);
            EXPECT(q.define(stmt,&def,h.error,1,&value,-1,3,NULL,NULL,NULL,0)==-1);
            EXPECT(!def && value==8359291);
            I code=0;
            unsigned char message[128];
            EXPECT(!a.get(h.error,1,NULL,&code,message,sizeof(message),2) && code==6);
            P foreign=stmt;
            EXPECT(q.define(stmt,&foreign,h.error,1,&value,4,3,NULL,NULL,NULL,0)==-2);
            EXPECT(!q.define(stmt,&def,h.error,1,&value,4,3,NULL,NULL,NULL,0) && def);
            EXPECT(a.get(h.error,1,NULL,NULL,NULL,0,2)==100);
            // The trace records snapshot presence only. Neither buffer is used.
            EXPECT(q.execute(h.svc,stmt,h.error,7,19,sql,&value,UINT32_MAX)==-1);
            EXPECT(!a.get(h.error,1,NULL,&code,message,sizeof(message),2) && code==3);
            EXPECT(!strcmp((char *)message,"ALT-00003: Unsupported OCI operation or argument."));
            EXPECT(q.execute(h.svc,stmt,h.error,0,0,sql,NULL,0)==-1);
            EXPECT(q.execute(h.svc,stmt,h.error,0,0,NULL,&value,0)==-1);
            EXPECT(q.execute(h.svc,stmt,h.error,1,0,NULL,NULL,16)==-1);
            EXPECT(q.execute(h.svc,stmt,h.error,0,1,NULL,NULL,16)==-1);
            EXPECT(q.execute(h.svc,stmt,h.error,0,0,sql,NULL,16)==-1);
            EXPECT(q.execute(h.svc,stmt,h.error,0,0,NULL,&value,16)==-1);
            EXPECT(q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,17)==-1);
            EXPECT(!q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,16));
            EXPECT(a.get(h.error,1,NULL,NULL,NULL,0,2)==100);
            EXPECT(value==8359291);
            EXPECT(!q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,0));
            EXPECT(a.get(h.error,1,NULL,NULL,NULL,0,2)==100);
            EXPECT(!rejected(a,q,stmt,h.error,"select user from dual where 1=1","SYNTAX [stmt=6]"));
            EXPECT(!rejected(a,q,stmt,h.error,
                "alter session set current_schema = PRIVATE_FIXTURE","SYNTAX [stmt=7]"));
            const char block[]="begin :user := sys_context('PRIVATE_FIXTURE','SYSDATE'); end;";
            EXPECT(!rejected(a,q,stmt,h.error,block,"SYNTAX [stmt=8]"));
            EXPECT(!rejected(a,q,stmt,h.error,
                "select * from v$version where 1=1 /* PRIVATE_FIXTURE */","SYNTAX [stmt=9]"));
            EXPECT(!rejected(a,q,stmt,h.error,
                "select 'USER',q'[PRIVATE_FIXTURE '' from dual]' from all_objects","SYNTAX [stmt=10]"));
            EXPECT(!rejected(a,q,stmt,h.error,
                "select sysdate from nls_session_parameters","UNKNOWN_NAME"));
            EXPECT(q.prepare(stmt,h.error,sql,65537,1,0)==-1);
            EXPECT(q.prepare(stmt,h.error,sql,sizeof(sql),1,0)==-1);
            EXPECT(!rejected(a,q,stmt,h.error,
                "declare PRIVATE_FIXTURE_LOCAL number; begin "
                "dbms_output.get_line(:PRIVATE_FIXTURE_LINE,:PRIVATE_FIXTURE_STATUS); end;",
                "SYNTAX [stmt=14]"));
            EXPECT(map->count==2 && map->slots[0].stmt==8 && map->slots[1].stmt==14);
            EXPECT(map->slots[0].length==sizeof(block)-1 && !memcmp(map->slots[0].text,block,sizeof(block)-1));
            SecureZeroMemory(map,sizeof(*map));
            EXPECT(UnmapViewOfFile(map) && CloseHandle(section));
        }
        EXPECT(!q.end(h.svc,h.error,h.session,0));
        EXPECT(!s.detach(h.server,h.error,0));
    }
    EXPECT(!a.drop(stmt,4) && !release_login(a,h) && FreeLibrary(dll));
    return 0;
}
