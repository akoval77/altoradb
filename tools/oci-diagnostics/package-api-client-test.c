// Compiled in isolation with just the public header and static archive.
#include "package-api.h"
#include <assert.h>
#include <stdlib.h>
#include <string.h>

static void prepare(PackageCommand *command,PackageProfile profile,const char *sql,
                    PackageKind kind,uint8_t part) {
    uint8_t text[512];
    size_t bytes=0;
    for (const unsigned char *p=(const unsigned char *)sql;*p;p++) {
        assert(bytes+2<=sizeof(text));
        if (profile==PACKAGE_UTF16LE) {
            // The only non-ASCII byte in these synthetic CP1251 literals is ё.
            uint16_t c=*p==0xb8 ? 0x451 : *p;
            text[bytes++]=(uint8_t)c;
            text[bytes++]=(uint8_t)(c>>8);
        } else text[bytes++]=*p;
    }
    PackageStatus status=package_command_prepare(command,text,bytes);
    memset(text,0,sizeof(text));
    assert(status==(kind==PACKAGE_NONE ? PACKAGE_INPUT : PACKAGE_OK));
    assert(package_command_kind(command)==kind && package_command_part(command)==part);
}

static void routing(PackageSession *session,PackageProfile profile) {
    static const char *const rejected[]={
        "/* begin */", "commit", "update t set x=1", "create table t(x number)",
        "call p()", "drop package p", "alter package p compile unknown",
        "select 'create package p' from dual", "select * from user_source_suffix",
        "select * from all_errors", "select * from sys.user_source", "select * from user_users",
        "select * from other.all_source", "select * from sys.all_arguments2",
        "select * from user_source where name='x' and type='BODY'",
        "select * from user_source where name=:name", "select * from user_source where type='x''",
        "select * from user_source where package_name='x'",
        "select * from user_arguments where name='x'", "select * from user_errors where name='x'",
        "select * from user_arguments order by line", "select * from user_source order by piece",
        "select * from user_source; select * from user_arguments",
        "select * from user_errors /*", "select *,text from user_source",
        "select name from user_source", "select status from user_objects",
        "select owner,object_name,object_type,status from user_objects",
        "select schema_name,object_name,object_type,status from sys.all_objects",
        "select schema_name,object_name,object_type,status,status from user_objects",
        "select * from user_objects", "select * from sys.all_source join user_source"
    };
    static const char *const selects[]={
        " /* from user_errors */ SeLeCt * FrOm user_source where name='O''Neil -- \xb8' order by line",
        "select * from Sys /* ignored */ . all_source where TYPE='ORDER BY -- FROM';",
        "select * from user_errors",
        "select owner,name,type,line,position,text from sys.all_errors",
        "select * from user_procedures order by procedure_name",
        "select * from sys.all_procedures",
        "select * from USER_ARGUMENTS where package_name='other_name' order by position",
        "select * from sys.all_arguments order by POSITION",
        "select schema_name,object_name,object_type,status from user_objects order by object_type",
        "select owner, object_name, object_type, status from sys.all_objects order by object_type"
    };
    PackageCommand *ddl=NULL,*query=NULL;
    assert(package_command_create(session,&ddl)==PACKAGE_OK);
    assert(package_command_create(session,&query)==PACKAGE_OK);
    assert(package_command_kind(query)==PACKAGE_NONE);
    for (unsigned i=0;i<sizeof(rejected)/sizeof(*rejected);i++)
        prepare(query,profile,rejected[i],PACKAGE_NONE,0);
    prepare(ddl,profile,"create package BODY /* schema */ .p as procedure f; end;",
            PACKAGE_DDL,PACKAGE_SPECIFICATION);
    prepare(ddl,profile,"alter package body.p compile specification",PACKAGE_DDL,PACKAGE_SPECIFICATION);
    prepare(ddl,profile,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    prepare(ddl,profile,"create or replace package body body.p as procedure f is "
            "begin null; end; end;",PACKAGE_DDL,PACKAGE_BODY);

    prepare(query,profile,"-- select * from user_source\r\n BeGin p.f(:s,:n); end;",PACKAGE_BLOCK,0);
    prepare(query,profile,"Declare x number; begin null; end;",PACKAGE_BLOCK,0);
    for (unsigned i=0;i<sizeof(selects)/sizeof(*selects);i++)
        prepare(query,profile,selects[i],PACKAGE_SELECT,0);
    assert(package_command_free(&query)==PACKAGE_OK && !query);
    assert(package_command_kind(ddl)==PACKAGE_DDL && package_command_part(ddl)==PACKAGE_BODY);
    assert(package_command_free(&ddl)==PACKAGE_OK && !ddl);
}

static void mismatch(PackageSession *session) {
    PackageCommand *query=NULL;
    assert(package_command_create(session,&query)==PACKAGE_OK);
    static const char sql[]="select * from user_errors";
    assert(package_command_prepare(query,sql,sizeof(sql)-1)==PACKAGE_PROTOCOL);
    assert(package_command_kind(query)==PACKAGE_NONE);
    assert(package_command_prepare(query,sql,sizeof(sql)-1)==PACKAGE_INPUT);
    assert(package_command_free(&query)==PACKAGE_OK);
}

int main(int argc,char **argv) {
    assert(argc==3);
    uint16_t port=(uint16_t)atoi(argv[1]);
    PackageProfile profile=!strcmp(argv[2],"utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251;
    PackageSession *session=NULL;
    PackageCommand *first=NULL,*second=NULL,*third=NULL;
    assert(package_session_open(&session,port,5000,0)==PACKAGE_INPUT);
    assert(package_session_open(&session,port,5000,profile)==PACKAGE_OK && session);
    assert(package_session_open(&session,port,5000,profile)==PACKAGE_INPUT);
    assert(package_command_create(session,&first)==PACKAGE_OK);
    assert(package_command_create(session,&second)==PACKAGE_OK);
    assert(package_command_create(session,&third)==PACKAGE_OK);
    assert(package_command_free(&second)==PACKAGE_OK && !second);
    if (!strcmp(argv[2],"mismatch")) mismatch(session);
    else routing(session,profile);
    package_session_close(&session);
    assert(!session);
    assert(package_command_create(session,&second)==PACKAGE_INPUT && !second);
    assert(package_command_free(&first)==PACKAGE_OK && !first);
    assert(package_command_free(&third)==PACKAGE_OK && !third);
    return 0;
}
