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
        "/* begin */", "commit", "ROLLBACK", "update t set x=1", "create table t(x number)",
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

typedef struct {
    uint8_t data[2*64];
    int16_t indicator[2];
    uint16_t length[2],rcode[2];
} Column;

typedef struct {
    PackageSession *session;
    PackageCommand *ddl,*block,*query;
    PackageParam *param;
    PackageBindId bind;
    PackageDefineId define;
    Column columns[8];
    int32_t input,output;
    int16_t indicator;
    uint16_t length,rcode;
} Commands;

static void register_columns(Commands *c,PackageProfile profile) {
    PackageBuffer input={&c->input,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
    assert(!package_command_param_count(c->block) && !package_command_param_count(c->ddl));
    assert(package_command_param_count(c->query)==8);
    assert(!package_command_param_get(c->query,0) && !package_command_param_get(c->query,9));
    assert(package_command_define_by_pos(c->block,1,&c->define,input,1,0)==PACKAGE_INPUT);
    assert(package_command_define_by_pos(c->ddl,1,&c->define,input,1,0)==PACKAGE_INPUT);
    assert(!c->define.generation && !c->define.position);
    unsigned unit=profile==PACKAGE_UTF16LE ? 2 : 1;
    for (unsigned i=0;i<8;i++) {
        PackageParam *param=package_command_param_get(c->query,i+1);
        const PackageAttributes *a=package_command_param_attributes(c->query,param);
        assert(a && a->is_null==(i==7));
        int number=i==4 || i==7;
        if (number) {
            assert(a->data_type==PACKAGE_SQLT_NUM && a->data_size==22 && a->precision==19);
        } else {
            assert(a->data_type==PACKAGE_SQLT_CHR && a->charset_id==profile);
            assert(a->data_size==a->char_size*unit);
        }
        if (!i) {
            assert(a->name_bytes==11*unit && a->name[0]=='S' && a->name[unit]=='C');
            assert(a->name[1]==(unit==2 ? 0 : 'C') && !a->name[a->name_bytes]);
            c->param=param;
        } else {
            package_param_free(&param);
            assert(!param);
        }
        Column *col=&c->columns[i];
        PackageBuffer b={col->data,col->indicator,col->length,col->rcode,
                         number ? PACKAGE_SQLT_INT : PACKAGE_SQLT_STR,number ? 1u : 64u};
        assert(package_command_define_by_pos(c->query,i+1,&c->define,b,2,0)==PACKAGE_OK);
        assert(c->define.generation && c->define.position==i+1);
    }
}

static void setup(Commands *c,PackageProfile profile) {
    PackageSession *s=c->session;
    assert(package_command_create(s,&c->ddl)==PACKAGE_OK);
    assert(package_command_create(s,&c->block)==PACKAGE_OK);
    assert(package_command_create(s,&c->query)==PACKAGE_OK);
    prepare(c->ddl,profile,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    prepare(c->query,profile,"select * from user_arguments order by position",PACKAGE_SELECT,0);
    prepare(c->block,profile,"begin p.f(:a,:b); end;",PACKAGE_BLOCK,0);
    const PackageBlockDescription *d=package_command_describe(c->block);
    assert(d && d->count==2 && !strcmp(d->slots[0].name,"A") && !strcmp(d->slots[1].name,"B"));
    assert(d->slots[0].direction==PACKAGE_IN && d->slots[1].direction==PACKAGE_OUT);
    assert(!d->slots[0].width && !d->slots[1].width);
    assert(!package_command_describe(c->query) && !package_command_describe(c->ddl));

    PackageBindId out=0;
    PackageBuffer input={&c->input,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
    PackageBuffer output={&c->output,&c->indicator,&c->length,&c->rcode,PACKAGE_SQLT_INT,4};
    assert(package_command_bind_by_pos(c->ddl,1,&out,input)==PACKAGE_INPUT);
    assert(package_command_bind_by_name(c->query,":a",&out,input)==PACKAGE_INPUT && !out);
    assert(package_command_bind_by_name(c->block,":a",&c->bind,input)==PACKAGE_OK && c->bind);
    assert(package_command_bind_by_pos(c->block,2,&out,output)==PACKAGE_OK && out);
    assert(package_command_bind_by_pos(c->block,2,&c->bind,output)==PACKAGE_INPUT);

    assert(package_command_execute(c->query,s,0,PACKAGE_DESCRIBE_ONLY)==PACKAGE_OK);
    register_columns(c,profile);
}

static void check_ownership(Commands *c,Commands *other) {
    PackageCommand *plans[]={c->ddl,c->block,c->query};
    for (unsigned i=0;i<3;i++) {
        unsigned n=plans[i]!=c->query;
        assert(package_command_execute(plans[i],other->session,n,0)==PACKAGE_INPUT);
        assert(package_command_execute(plans[i],c->session,!n,0)==PACKAGE_INPUT);
        assert(package_command_execute(plans[i],c->session,n,1)==PACKAGE_INPUT);
        if (n) assert(package_command_execute(plans[i],c->session,1,PACKAGE_DESCRIBE_ONLY)==PACKAGE_INPUT);
        assert(package_command_close_cursor(plans[i])==PACKAGE_INPUT);
        PackageFetch f=package_command_fetch(plans[i],2,PACKAGE_FETCH_NEXT,0,0);
        assert(f.rc==PACKAGE_FETCH_ERROR && f.status==PACKAGE_INPUT);
    }
    PackageBuffer b={&other->input,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
    PackageBindId bind=other->bind;
    PackageDefineId define=other->define;
    assert(package_command_bind_by_pos(c->block,1,&bind,b)==PACKAGE_INPUT && bind==other->bind);
    assert(package_command_define_by_pos(c->query,8,&define,b,1,0)==PACKAGE_INPUT);
    assert(define.generation==other->define.generation && define.position==8);
    assert(!package_command_param_attributes(c->query,other->param));
}

static void fetch(PackageCommand *query,PackageStatus status,int rc,uint32_t rows,uint32_t total) {
    PackageFetch f=package_command_fetch(query,2,PACKAGE_FETCH_NEXT,0,0);
    assert(f.status==status && f.rc==rc);
    assert(package_command_rows_fetched(query)==rows && package_command_row_count(query)==total);
}

static void call(Commands *c,int32_t value,int32_t expected) {
    c->input=value;
    c->indicator=-1;
    c->length=c->rcode=99;
    assert(package_command_execute(c->block,c->session,1,PACKAGE_DEFAULT)==PACKAGE_OK);
    assert(!c->indicator && !c->rcode && c->length==4 && c->output==expected);
}

static void invalid_execute(Commands *c,uint32_t iterations,uint32_t mode) {
    PackageCommand *q=c->query;
    assert(package_command_execute(q,c->session,0,PACKAGE_DEFAULT)==PACKAGE_OK);
    fetch(q,PACKAGE_OK,0,2,2);
    assert(package_command_execute(q,c->session,iterations,mode)==PACKAGE_INPUT);
    assert(!package_command_rows_fetched(q) && !package_command_row_count(q));
    fetch(q,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);
}

static void execute(Commands *c,PackageSession *other) {
    PackageCommand *q=c->query;
    PackageSession *s=c->session;
    invalid_execute(c,1,PACKAGE_DEFAULT);
    invalid_execute(c,0,1);
    assert(package_command_execute(q,s,0,PACKAGE_DEFAULT)==PACKAGE_OK);
    fetch(q,PACKAGE_OK,0,2,2);
    assert(package_command_execute(q,other,0,PACKAGE_DEFAULT)==PACKAGE_INPUT);
    assert(package_command_rows_fetched(q)==2 && package_command_row_count(q)==2);
    assert(c->columns[4].data[0]==1 && c->columns[4].data[1]==2);
    assert(c->columns[7].indicator[0]==-1 && c->columns[7].indicator[1]==-1);
    Column before[8];
    memcpy(before,c->columns,sizeof(before));
    call(c,4,3);
    assert(package_command_execute(c->ddl,s,1,0)==PACKAGE_OK);
    call(c,2,1);
    assert(!memcmp(before,c->columns,sizeof(before)));
    fetch(q,PACKAGE_OK,PACKAGE_NO_DATA,1,3);
    assert(c->columns[4].data[0]==3 && c->columns[4].data[1]==2);
    assert(!c->columns[7].indicator[0] && c->columns[7].data[0]==16);
    fetch(q,PACKAGE_OK,PACKAGE_NO_DATA,0,3);
    assert(package_command_close_cursor(q)==PACKAGE_OK);
    fetch(q,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);

    assert(package_command_execute(q,s,0,0)==PACKAGE_OK);
    // Only the very last DATA_LENGTH overflows its one-byte signed target.
    memset(c->columns,0x55,sizeof(c->columns));
    memcpy(before,c->columns,sizeof(before));
    fetch(q,PACKAGE_OUTPUT,PACKAGE_FETCH_ERROR,0,0);
    assert(!memcmp(before,c->columns,sizeof(before)) && c->output==1);
    fetch(q,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);
    assert(package_command_execute(q,s,0,0)==PACKAGE_OK);
    assert(package_command_execute(q,s,0,PACKAGE_DESCRIBE_ONLY)==PACKAGE_OK);
    fetch(q,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);
    assert(package_command_param_attributes(q,c->param));
    assert(package_command_free(&c->block)==PACKAGE_OK);
    assert(package_command_free(&c->query)==PACKAGE_OK);
    assert(package_command_free(&c->ddl)==PACKAGE_OK);
    package_param_free(&c->param);
}

static void interleaved(PackageSession *session,uint16_t port) {
    Commands a={.session=session},b={0};
    assert(package_session_open(&b.session,port,5000,PACKAGE_UTF16LE)==PACKAGE_OK);
    setup(&a,PACKAGE_CP1251);
    setup(&b,PACKAGE_UTF16LE);
    check_ownership(&a,&b);
    check_ownership(&b,&a);
    execute(&a,b.session);
    execute(&b,a.session);
    package_session_close(&b.session);
}

static const char query_sql[]="select * from user_arguments order by position";
static const char block_sql[]="begin p.f(:a,:b); end;";

static void diagnostic(PackageCommand *command,const char *code) {
    PackageResult r=package_command_result(command);
    assert(!strcmp(r.code,code) && !r.part && !r.invalid && !r.line && !r.column);
}

static void reprepare(PackageSession *s) {
    Commands c={.session=s};
    setup(&c,PACKAGE_CP1251);
    PackageCommand *q=c.query;
    assert(package_command_execute(c.ddl,s,1,0)==PACKAGE_OK);
    PackageResult warning=package_command_result(c.ddl);
    assert(warning.invalid && warning.part==PACKAGE_BODY && warning.line==9 && warning.column==14);
    assert(!strcmp(warning.code,"UNKNOWN_NAME"));

    // R refused on a live plan. Keep the handle, both bindings and cursor.
    assert(package_command_free(&c.block)==PACKAGE_REJECTED && c.block);
    assert(package_command_execute(q,s,0,0)==PACKAGE_OK);
    fetch(q,PACKAGE_OK,0,2,2);
    diagnostic(c.block,"PLAN_BUSY");
    assert(package_command_prepare(q,block_sql,sizeof(block_sql)-1)==PACKAGE_REJECTED);
    diagnostic(q,"PLAN_BUSY");
    assert(package_command_param_attributes(q,c.param));
    assert(package_command_rows_fetched(q)==2 && package_command_row_count(q)==2);
    call(&c,4,3);
    diagnostic(c.block,"");
    fetch(q,PACKAGE_OK,PACKAGE_NO_DATA,1,3);
    diagnostic(q,"");

    // Once R succeeds, even a local text error kills the previous cursor.
    assert(package_command_prepare(q,"",0)==PACKAGE_INPUT);
    assert(package_command_kind(q)==PACKAGE_NONE && !package_command_param_attributes(q,c.param));
    fetch(q,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);
    prepare(q,PACKAGE_CP1251,query_sql,PACKAGE_SELECT,0);
    assert(!package_command_param_attributes(q,c.param));
    PackageBuffer b={&c.input,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
    assert(package_command_define_by_pos(q,8,&c.define,b,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(q,s,0,0)==PACKAGE_OK);
    fetch(q,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0); // no surviving arrays

    assert(package_command_execute(c.block,s,1,0)==PACKAGE_REJECTED);
    diagnostic(c.block,"STALE_PACKAGE");
    assert(!package_command_describe(c.block) && c.output==3);
    assert(package_command_execute(c.block,s,1,0)==PACKAGE_INPUT);
    assert(package_command_prepare(c.block,block_sql,sizeof(block_sql)-1)==PACKAGE_REJECTED);
    assert(package_command_kind(c.block)==PACKAGE_NONE);
    assert(!strcmp(package_command_result(c.ddl).code,"UNKNOWN_NAME"));
    assert(package_command_execute(c.ddl,s,1,0)==PACKAGE_REJECTED);
    diagnostic(c.ddl,"DDL_DISABLED");
    diagnostic(c.block,"INVALID_PACKAGE");
    prepare(c.block,PACKAGE_CP1251,block_sql,PACKAGE_BLOCK,0);
    diagnostic(c.block,"");
    assert(package_command_bind_by_pos(c.block,1,&c.bind,b)==PACKAGE_INPUT);
    assert(package_command_execute(c.block,s,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.ddl,s,1,0)==PACKAGE_OK);
    PackageResult ok=package_command_result(c.ddl);
    assert(ok.part==PACKAGE_BODY && !ok.invalid && !ok.line && !ok.column && !ok.code[0]);
    assert(package_command_free(&c.ddl)==PACKAGE_OK);
    assert(!strcmp(warning.code,"UNKNOWN_NAME"));
    assert(package_command_free(&c.block)==PACKAGE_OK);
    assert(package_command_free(&q)==PACKAGE_OK);
    package_param_free(&c.param);
}

static void refusals(PackageSession *s) {
    Commands c={.session=s};
    setup(&c,PACKAGE_CP1251);
    PackageCommand *q=c.query;
    assert(package_command_execute(q,s,0,0)==PACKAGE_OK);
    fetch(q,PACKAGE_REJECTED,PACKAGE_FETCH_ERROR,0,0);
    diagnostic(q,"NO_CURSOR");
    assert(package_command_param_attributes(q,c.param));
    fetch(q,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);
    assert(package_command_execute(q,s,0,0)==PACKAGE_OK);
    fetch(q,PACKAGE_OK,0,2,2);
    assert(package_command_close_cursor(q)==PACKAGE_REJECTED);
    diagnostic(q,"NO_STATEMENT");
    assert(package_command_kind(q)==PACKAGE_NONE && !package_command_param_attributes(q,c.param));
    assert(package_command_free(&q)==PACKAGE_OK);
    package_param_free(&c.param);

    prepare(c.block,PACKAGE_CP1251,"begin p.g(:t); end;",PACKAGE_BLOCK,0);
    uint8_t text[8]={99};
    int16_t indicator=-1;
    PackageBuffer b={text,&indicator,NULL,NULL,PACKAGE_SQLT_STR,sizeof(text)};
    PackageBindId id=0;
    assert(package_command_execute(c.block,s,1,0)==PACKAGE_INPUT); // missing Bind, no E
    assert(package_command_bind_by_pos(c.block,1,&id,b)==PACKAGE_OK);
    assert(package_command_execute(c.block,s,1,0)==PACKAGE_OUTPUT); // E succeeded
    assert(text[0]==99 && indicator==-1);
    diagnostic(c.block,"");
    assert(package_command_free(&c.block)==PACKAGE_REJECTED);
    assert(package_command_kind(c.block)==PACKAGE_NONE);
    diagnostic(c.block,"NO_STATEMENT");
    assert(package_command_free(&c.block)==PACKAGE_OK);
    assert(package_command_free(&c.ddl)==PACKAGE_OK);
}

static void tx_ok(PackageTxResult result) {
    assert(result.status==PACKAGE_OK && !result.uncertain && !result.code[0]);
}

static void invalid_name(PackageSession *s,const char *name,size_t bytes) {
    PackageTxResult save=package_session_savepoint(s,name,bytes);
    PackageTxResult back=package_session_rollback_to(s,name,bytes);
    assert(save.status==PACKAGE_INPUT && !save.code[0] && !save.uncertain);
    assert(back.status==PACKAGE_INPUT && !back.code[0] && !back.uncertain);
}

static void savepoints(PackageSession *a,PackageSession *b) {
    const char *bad[]={"","1","_1","$"," A","A ","A\t","A\n","A.B","A;",
                       "A--","A/**/","A#","A'","A\"","A\x80","\xc3\xa9"};
    for (size_t i=0;i<sizeof(bad)/sizeof(bad[0]);i++) invalid_name(a,bad[i],strlen(bad[i]));
    invalid_name(a,NULL,1);
    invalid_name(a,"A",SIZE_MAX);
    invalid_name(a,"A\0B",3);
    invalid_name(a,"A",2);
    // Neither span ends with NUL. The invalid suffix must not be read.
    char name[31];
    memset(name,'x',sizeof(name));
    invalid_name(a,name,31);
    name[30]=';';
    tx_ok(package_session_savepoint(a,name,30));
    tx_ok(package_session_rollback_to(a,name,30));
    tx_ok(package_session_savepoint(a,"S_1$",4));
    PackageTxResult absent=package_session_rollback_to(b,"s_1$",4);
    assert(absent.status==PACKAGE_REJECTED && !absent.uncertain);
    tx_ok(package_session_savepoint(b,"s_1$",4));
    PackageTxResult keyword=package_session_savepoint(b,"select",6);
    assert(keyword.status==PACKAGE_REJECTED && !keyword.uncertain);
    tx_ok(package_session_rollback_to(b,"S_1$",4));
    assert(!strcmp(absent.code,"NO_SAVEPOINT") && !strcmp(keyword.code,"SYNTAX"));
    tx_ok(package_session_savepoint(a,"SAVEPOINT",9));
    tx_ok(package_session_rollback_to(a,"savepoint",9));
    tx_ok(package_session_rollback_to(a,"s_1$",4));
    tx_ok(package_session_rollback_to(a,"S_1$",4));
}

static void transactions(uint16_t port,PackageProfile profile) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL;
    assert(package_environment_create(&env,port,5000,profile)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    savepoints(a,b);
    tx_ok(package_session_commit(a));
    tx_ok(package_session_rollback(b));
    tx_ok(package_session_rollback(a));
    tx_ok(package_session_commit(b));

    // Each channel has one transient code buffer. Keep a copy through
    // another exchange, even after both sessions have gone away.
    PackageTxResult refused=package_session_commit(a);
    assert(refused.status==PACKAGE_REJECTED && !refused.uncertain);
    tx_ok(package_session_rollback(a));
    package_environment_close(&env);
    assert(!strcmp(refused.code,"TX_DISABLED"));
}

static void commit_refusals(uint16_t port,PackageProfile profile) {
    // A fresh connection for each outcome. Never retry a rejected commit.
    const char *codes[]={"JOURNAL_OVERFLOW","JOURNAL_WRITE_FAILED",
                         "JOURNAL_SYNC_FAILED","RECOVERY_REQUIRED"};
    for (size_t i=0;i<sizeof(codes)/sizeof(codes[0]);i++) {
        PackageSession *s=NULL;
        assert(package_session_open(&s,port,5000,profile)==PACKAGE_OK);
        PackageTxResult result=package_session_commit(s);
        assert(result.status==PACKAGE_REJECTED && result.uncertain==(i!=0));
        if (!i) tx_ok(package_session_rollback(s)); // explicit cleanup before publication
        package_session_close(&s);
        assert(!strcmp(result.code,codes[i]));
    }
}

static void limits(PackageSession **session,int excess) {
    PackageSession *s=*session;
    PackageCommand *plans[17]={0},*ddl=NULL;
    for (unsigned i=0;i<17;i++) {
        assert(package_command_create(s,&plans[i])==PACKAGE_OK);
        if (i<16) prepare(plans[i],PACKAGE_CP1251,i%2 ? block_sql : query_sql,
                          i%2 ? PACKAGE_BLOCK : PACKAGE_SELECT,0);
    }
    assert(package_command_create(s,&ddl)==PACKAGE_OK);
    char text[257];
    memset(text,' ',228);
    strcpy(text+228,"alter package p compile body");
    prepare(ddl,PACKAGE_CP1251,text,PACKAGE_DDL,PACKAGE_BODY);
    PackageStatus status=package_command_prepare(plans[16],query_sql,sizeof(query_sql)-1);
    if (excess) {
        assert(status==PACKAGE_PROTOCOL && package_command_kind(ddl)==PACKAGE_NONE);
        for (unsigned i=0;i<17;i++) assert(package_command_kind(plans[i])==PACKAGE_NONE);
    } else {
        assert(status==PACKAGE_REJECTED);
        tx_ok(package_session_commit(s));
        tx_ok(package_session_rollback(s));
        diagnostic(plans[16],"STATEMENT_LIMIT");
        assert(package_command_execute(ddl,s,1,0)==PACKAGE_OK);
        diagnostic(plans[16],"STATEMENT_LIMIT");
        assert(package_command_free(&plans[1])==PACKAGE_OK);
        prepare(plans[16],PACKAGE_CP1251,query_sql,PACKAGE_SELECT,0);
        diagnostic(plans[16],"");
        assert(package_command_execute(plans[0],s,0,0)==PACKAGE_OK);
        assert(package_command_describe(plans[3]));
    }
    package_session_close(session);
    for (unsigned i=0;i<17;i++) {
        if (!plans[i]) continue;
        assert(package_command_kind(plans[i])==PACKAGE_NONE);
        assert(package_command_free(&plans[i])==PACKAGE_OK);
    }
    assert(package_command_free(&ddl)==PACKAGE_OK);
}

static void loss(PackageSession **session,const char *mode,uint16_t port) {
    PackageSession *s=*session,*other=NULL;
    if (!strcmp(mode,"bad-F"))
        assert(package_session_open(&other,port,5000,PACKAGE_CP1251)==PACKAGE_OK);
    Commands c={.session=s};
    setup(&c,PACKAGE_CP1251);
    assert(package_command_execute(c.query,s,0,0)==PACKAGE_OK);
    if (!strcmp(mode,"lost-G")) assert(package_command_execute(c.ddl,s,1,0)==PACKAGE_TRANSPORT);
    else if (!strcmp(mode,"lost-E")) assert(package_command_execute(c.block,s,1,0)==PACKAGE_TRANSPORT);
    else fetch(c.query,PACKAGE_PROTOCOL,PACKAGE_FETCH_ERROR,0,0);

    PackageCommand *fresh=NULL;
    assert(package_command_create(s,&fresh)==PACKAGE_INPUT);
    assert(package_command_kind(c.ddl)==PACKAGE_NONE && !package_command_part(c.ddl));
    assert(!package_command_describe(c.block) && !package_command_param_attributes(c.query,c.param));
    assert(package_command_execute(c.ddl,s,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.block,s,1,0)==PACKAGE_INPUT);
    fetch(c.query,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);
    assert(package_command_prepare(c.query,query_sql,sizeof(query_sql)-1)==PACKAGE_INPUT);
    package_session_close(session);
    if (other) {
        // The other socket has the same H session and P plan IDs.
        assert(package_command_create(other,&fresh)==PACKAGE_OK);
        prepare(fresh,PACKAGE_CP1251,query_sql,PACKAGE_SELECT,0);
        assert(package_command_execute(c.query,other,0,0)==PACKAGE_INPUT);
        assert(package_command_execute(c.ddl,other,1,0)==PACKAGE_INPUT);
        assert(!package_command_param_attributes(fresh,c.param));
        assert(package_command_free(&fresh)==PACKAGE_OK);
        package_session_close(&other);
    }
    package_param_free(&c.param);
    assert(package_command_free(&c.ddl)==PACKAGE_OK);
    assert(package_command_free(&c.query)==PACKAGE_OK);
    assert(package_command_free(&c.block)==PACKAGE_OK);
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

static void environment(uint16_t port) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL;
    PackageCommand *cmd=NULL,*direct=NULL;
    assert(package_environment_create(&env,port,5000,PACKAGE_UTF16LE)==PACKAGE_OK);
    assert(package_environment_command(env,&cmd)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    prepare(cmd,PACKAGE_UTF16LE,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_INPUT);
    assert(package_command_execute(cmd,b,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(cmd,a,1,0)==PACKAGE_OK);
    assert(package_environment_end(env,&a)==PACKAGE_OK && !a);
    assert(package_command_kind(cmd)==PACKAGE_NONE);
    prepare(cmd,PACKAGE_UTF16LE,query_sql,PACKAGE_SELECT,0);
    PackageParam *param=package_command_param_get(cmd,1);
    assert(param && package_command_param_attributes(cmd,param)->charset_id==PACKAGE_UTF16LE);
    assert(package_command_create(b,&direct)==PACKAGE_OK);
    prepare(direct,PACKAGE_UTF16LE,block_sql,PACKAGE_BLOCK,0);
    package_environment_close(&env);
    assert(!env && !package_command_describe(direct));
    assert(!package_command_param_attributes(cmd,param));
    package_param_free(&param);
    assert(package_command_free(&cmd)==PACKAGE_OK);
    assert(package_command_free(&direct)==PACKAGE_OK);
}

static void temporary(uint16_t port,PackageProfile profile) {
    PackageEnvironment *env=NULL;
    PackageSession *sessions[2]={0};
    PackageCommand *plans[2][16]={{0}},*ddl=NULL,*block=NULL,*query=NULL;
    assert(package_environment_create(&env,port,5000,profile)==PACKAGE_OK);
    for (unsigned i=0;i<2;i++) assert(package_environment_open(env,&sessions[i])==PACKAGE_OK);
    assert(package_environment_command(env,&ddl)==PACKAGE_OK);
    assert(package_environment_command(env,&block)==PACKAGE_OK);
    assert(package_environment_command(env,&query)==PACKAGE_OK);
    prepare(ddl,profile,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    prepare(query,profile,"select * from dual",PACKAGE_NONE,0);
    // A and B have no free plan slots. Neither may be borrowed for P.
    for (unsigned i=0;i<2;i++) {
        for (unsigned j=0;j<16;j++) {
            assert(package_command_create(sessions[i],&plans[i][j])==PACKAGE_OK);
            prepare(plans[i][j],profile,block_sql,PACKAGE_BLOCK,0);
        }
    }
    prepare(block,profile,"/* \xb8 */\r\nbegin p.f(:a,:b); end;",PACKAGE_BLOCK,0);
    const PackageBlockDescription *d=package_command_describe(block);
    assert(d && d->count==2 && !strcmp(d->slots[0].name,"A") && d->slots[0].direction==PACKAGE_IN);
    assert(!strcmp(d->slots[1].name,"B") && d->slots[1].direction==PACKAGE_OUT);
    prepare(query,profile,query_sql,PACKAGE_SELECT,0);
    assert(package_command_param_count(query)==8 && package_command_describe(block)==d);
    assert(package_command_part(ddl)==PACKAGE_BODY);
    fetch(query,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);
    for (unsigned i=0;i<2;i++) {
        for (unsigned j=0;j<16;j++) {
            assert(package_command_describe(plans[i][j]));
            assert(package_command_free(&plans[i][j])==PACKAGE_OK);
        }
    }
    assert(package_command_free(&query)==PACKAGE_OK);
    assert(package_environment_end(env,&sessions[0])==PACKAGE_OK);
    assert(!package_command_describe(block) && package_command_kind(ddl)==PACKAGE_NONE);
    assert(package_command_free(&block)==PACKAGE_OK);
    assert(package_command_free(&ddl)==PACKAGE_OK);
    package_environment_close(&env);
}

static void temporary_failures(uint16_t port) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL;
    PackageCommand *cmd=NULL,*pending=NULL;
    assert(package_environment_create(&env,port,5000,PACKAGE_CP1251)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    assert(package_environment_command(env,&cmd)==PACKAGE_OK);
    assert(package_environment_command(env,&pending)==PACKAGE_OK);
    prepare(pending,PACKAGE_CP1251,query_sql,PACKAGE_SELECT,0);
    prepare(cmd,PACKAGE_CP1251,block_sql,PACKAGE_BLOCK,0);
    static const struct {
        const char *sql;
        PackageStatus status;
        const char *code;
    } failures[]={
        {block_sql,PACKAGE_BAD_VERSION,"BAD_VERSION"},
        {block_sql,PACKAGE_REJECTED,"INVALID_PACKAGE"},
        {query_sql,PACKAGE_REJECTED,"PLAN_BUSY"},
        {block_sql,PACKAGE_TRANSPORT,""},
        {query_sql,PACKAGE_PROTOCOL,""},
        {block_sql,PACKAGE_REJECTED,"NO_STATEMENT"},
        {query_sql,PACKAGE_TRANSPORT,""}
    };
    for (unsigned i=0;i<sizeof(failures)/sizeof(*failures);i++) {
        const char *sql=failures[i].sql;
        assert(package_command_prepare(cmd,sql,strlen(sql))==failures[i].status);
        assert(package_command_kind(cmd)==PACKAGE_NONE && !package_command_describe(cmd));
        assert(!package_command_param_count(cmd) && package_command_param_count(pending)==8);
        diagnostic(cmd,failures[i].code);
        assert(package_command_execute(cmd,a,1,0)==PACKAGE_INPUT);
        assert(package_command_execute(cmd,b,0,0)==PACKAGE_INPUT);
    }
    assert(package_command_free(&cmd)==PACKAGE_OK);
    assert(package_command_free(&pending)==PACKAGE_OK);
    // The listener has closed, but both original connections still work.
    PackageSession *sessions[]={a,b};
    for (unsigned i=0;i<2;i++) {
        assert(package_command_create(sessions[i],&cmd)==PACKAGE_OK);
        prepare(cmd,PACKAGE_CP1251,block_sql,PACKAGE_BLOCK,0);
        assert(package_command_free(&cmd)==PACKAGE_OK);
    }
    package_environment_close(&env);
}

// A owns fixed plans. B's block was assigned at Execute. The environment
// still has a deferred query and DDL waiting for their first valid Execute.
static void tx_plans(PackageSession *a,Commands *b,PackageProfile profile) {
    Commands direct={.session=a};
    setup(&direct,profile);
    PackageCommand *q=direct.query;
    const PackageAttributes *attr=package_command_param_attributes(q,direct.param);
    assert(attr && attr->charset_id==profile);
    assert(package_command_execute(direct.block,a,1,0)==PACKAGE_REJECTED);
    assert(package_command_execute(b->block,b->session,1,0)==PACKAGE_REJECTED);
    assert(package_command_execute(q,a,0,0)==PACKAGE_OK);
    PackageFetch first=package_command_fetch(q,1,PACKAGE_FETCH_NEXT,0,0);
    assert(first.status==PACKAGE_OK && first.rc==0);
    assert(direct.columns[4].data[0]==1 && direct.columns[7].indicator[0]==-1);
    Column before[8];
    memcpy(before,direct.columns,sizeof(before));
    tx_ok(package_session_savepoint(a,"keep",4));
    PackageTxResult absent=package_session_rollback_to(b->session,"keep",4);
    assert(absent.status==PACKAGE_REJECTED && !absent.uncertain);
    diagnostic(direct.block,"NO_DATA_FOUND");
    diagnostic(b->block,"TOO_MANY_ROWS");
    tx_ok(package_session_rollback_to(a,"KEEP",4));
    tx_ok(package_session_commit(a));
    tx_ok(package_session_rollback(a));
    assert(!strcmp(absent.code,"NO_SAVEPOINT"));
    diagnostic(direct.block,"NO_DATA_FOUND");
    diagnostic(b->block,"TOO_MANY_ROWS");
    assert(b->output==3 && !b->indicator && !b->rcode && b->length==4);
    assert(package_command_rows_fetched(q)==1 && package_command_row_count(q)==1);
    assert(package_command_param_attributes(q,direct.param)==attr);
    assert(!memcmp(before,direct.columns,sizeof(before)));
    fetch(q,PACKAGE_OK,0,2,3);
    assert(direct.columns[4].data[0]==2 && direct.columns[4].data[1]==3);
    assert(direct.columns[7].indicator[0]==-1 && !direct.columns[7].indicator[1]);
    assert(direct.columns[7].data[1]==16);
    fetch(q,PACKAGE_OK,PACKAGE_NO_DATA,0,3);
    assert(package_command_execute(direct.block,b->session,1,0)==PACKAGE_INPUT);
    call(&direct,2,1);
    diagnostic(b->block,"TOO_MANY_ROWS");
    assert(package_command_free(&direct.block)==PACKAGE_OK);
    assert(package_command_free(&direct.query)==PACKAGE_OK);
    assert(package_command_free(&direct.ddl)==PACKAGE_OK);
    package_param_free(&direct.param);
}

static void deferred(uint16_t port,PackageProfile profile) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL,*other=NULL;
    Commands c={0};
    assert(package_environment_create(&env,port,5000,profile)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    assert(package_session_open(&other,port,5000,profile)==PACKAGE_OK);
    assert(package_environment_command(env,&c.query)==PACKAGE_OK);
    assert(package_environment_command(env,&c.block)==PACKAGE_OK);
    assert(package_environment_command(env,&c.ddl)==PACKAGE_OK);
    prepare(c.ddl,profile,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    prepare(c.query,profile,query_sql,PACKAGE_SELECT,0);
    prepare(c.block,profile,"/* \xb8 */\r\nbegin p.f(:a,:b); end;",PACKAGE_BLOCK,0);
    register_columns(&c,profile);
    const PackageAttributes *attr=package_command_param_attributes(c.query,c.param);
    assert(attr && attr->charset_id==profile);
    // An explicit transaction on A must not select the deferred block's owner.
    tx_ok(package_session_commit(a));
    assert(package_command_execute(c.query,other,0,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.query,b,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.query,b,0,1)==PACKAGE_INPUT);
    fetch(c.query,PACKAGE_INPUT,PACKAGE_FETCH_ERROR,0,0);

    uint16_t bytes=4;
    PackageBuffer in={&c.input,NULL,&bytes,NULL,PACKAGE_SQLT_INT,4};
    PackageBuffer out={&c.output,&c.indicator,&c.length,&c.rcode,PACKAGE_SQLT_INT,4};
    PackageBindId id=0;
    c.output=99;
    assert(package_command_bind_by_name(c.block,"A",&c.bind,in)==PACKAGE_OK);
    assert(package_command_execute(c.block,a,1,0)==PACKAGE_INPUT); // missing OUT
    out.data=&c.input;
    assert(package_command_bind_by_pos(c.block,2,&id,out)==PACKAGE_OK);
    assert(package_command_execute(c.block,a,1,0)==PACKAGE_INPUT); // alias
    out.data=&c.output;
    assert(package_command_bind_by_pos(c.block,2,&id,out)==PACKAGE_OK);
    bytes=3;
    assert(package_command_execute(c.block,a,1,0)==PACKAGE_INPUT); // bad input length
    bytes=4;
    assert(package_command_execute(c.block,a,0,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.block,a,1,PACKAGE_DESCRIBE_ONLY)==PACKAGE_INPUT);
    assert(package_command_execute(c.block,other,1,0)==PACKAGE_INPUT && c.output==99);
    const PackageBlockDescription *before=package_command_describe(c.block);
    assert(package_command_execute(c.ddl,other,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.ddl,a,0,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.ddl,a,1,PACKAGE_DESCRIBE_ONLY)==PACKAGE_INPUT);
    c.session=b;
    call(&c,4,3);
    tx_plans(a,&c,profile);
    assert(package_command_describe(c.block)==before);
    assert(package_command_execute(c.block,a,1,0)==PACKAGE_INPUT);
    call(&c,2,1);
    assert(package_command_bind_by_pos(c.block,1,&c.bind,in)==PACKAGE_OK);

    assert(package_command_execute(c.ddl,b,1,0)==PACKAGE_OK);
    PackageResult warning=package_command_result(c.ddl);
    assert(warning.invalid && warning.part==PACKAGE_BODY && warning.line==9 && warning.column==14);
    assert(!strcmp(warning.code,"UNKNOWN_NAME"));
    assert(package_command_execute(c.ddl,a,1,0)==PACKAGE_INPUT);
    // The earlier E returned 1. Invalidating its plan must not change OUT.
    assert(package_command_execute(c.block,b,1,0)==PACKAGE_REJECTED);
    diagnostic(c.block,"STALE_PACKAGE");
    assert(!package_command_describe(c.block));
    assert(package_command_execute(c.block,b,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.block,a,1,0)==PACKAGE_INPUT);
    assert(c.output==1 && !c.indicator && !c.rcode && c.length==4);

    prepare(c.ddl,profile,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    assert(package_command_execute(c.ddl,b,1,0)==PACKAGE_REJECTED);
    diagnostic(c.ddl,"DDL_DISABLED");
    assert(package_command_execute(c.ddl,a,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(c.ddl,b,1,0)==PACKAGE_OK);
    PackageResult valid=package_command_result(c.ddl);
    assert(valid.part==PACKAGE_BODY && !valid.invalid && !valid.code[0]);
    assert(package_command_execute(c.query,a,0,PACKAGE_DESCRIBE_ONLY)==PACKAGE_OK);
    assert(package_command_execute(c.query,b,0,0)==PACKAGE_INPUT);
    assert(package_command_param_attributes(c.query,c.param)==attr);
    for (unsigned i=0;i<2;i++) {
        assert(package_command_execute(c.query,a,0,0)==PACKAGE_OK);
        fetch(c.query,PACKAGE_OK,0,2,2);
        assert(c.columns[4].data[0]==1 && c.columns[4].data[1]==2);
        assert(c.columns[7].indicator[0]==-1);
    }
    tx_ok(package_session_rollback(a));
    assert(package_command_param_attributes(c.query,c.param)==attr);
    fetch(c.query,PACKAGE_OK,PACKAGE_NO_DATA,1,3);
    assert(c.columns[4].data[0]==3 && c.columns[4].data[1]==2);
    assert(package_command_close_cursor(c.query)==PACKAGE_OK);
    Column *last=&c.columns[7];
    PackageBuffer lastbuf={last->data,last->indicator,last->length,last->rcode,PACKAGE_SQLT_INT,1};
    assert(package_command_define_by_pos(c.query,8,&c.define,lastbuf,2,0)==PACKAGE_OK);
    assert(package_command_free(&c.query)==PACKAGE_OK);
    assert(package_command_free(&c.block)==PACKAGE_OK);
    assert(package_command_free(&c.ddl)==PACKAGE_OK);
    package_param_free(&c.param);
    package_session_close(&other);
    package_environment_close(&env);
}

static void changed(uint16_t port) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL;
    PackageCommand *cmd=NULL;
    assert(package_environment_create(&env,port,5000,PACKAGE_CP1251)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    assert(package_environment_command(env,&cmd)==PACKAGE_OK);
    for (unsigned i=0;i<5;i++) {
        prepare(cmd,PACKAGE_CP1251,block_sql,PACKAGE_BLOCK,0);
        int32_t value=4,result=17;
        int16_t indicator=-1;
        PackageBuffer in={&value,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
        PackageBuffer out={&result,&indicator,NULL,NULL,PACKAGE_SQLT_INT,4};
        PackageBindId x=0,y=0;
        assert(package_command_bind_by_pos(cmd,1,&x,in)==PACKAGE_OK);
        assert(package_command_bind_by_pos(cmd,2,&y,out)==PACKAGE_OK);
        PackageStatus expected=i==0 || i==4 ? PACKAGE_REJECTED : PACKAGE_INPUT;
        assert(package_command_execute(cmd,a,1,0)==expected);
        diagnostic(cmd,i==0 ? "INVALID_PACKAGE" : i==4 ? "PLAN_BUSY" : "");
        assert(package_command_kind(cmd)==PACKAGE_NONE && !package_command_describe(cmd));
        assert(package_command_execute(cmd,a,1,0)==PACKAGE_INPUT);
        assert(package_command_execute(cmd,b,1,0)==PACKAGE_INPUT);
        assert(result==17 && indicator==-1);
    }
    // The refused R is still registered. A refused Free retains its handle.
    assert(package_command_free(&cmd)==PACKAGE_REJECTED && cmd);
    diagnostic(cmd,"PLAN_BUSY");
    assert(package_command_free(&cmd)==PACKAGE_OK);
    assert(package_environment_command(env,&cmd)==PACKAGE_OK);
    for (unsigned i=0;i<2;i++) {
        prepare(cmd,PACKAGE_CP1251,query_sql,PACKAGE_SELECT,0);
        PackageParam *param=package_command_param_get(cmd,8);
        assert(param && package_command_param_attributes(cmd,param)->is_null);
        PackageDefineId id={0};
        int32_t value=99;
        PackageBuffer col={&value,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
        assert(package_command_define_by_pos(cmd,8,&id,col,1,0)==PACKAGE_OK);
        assert(package_command_execute(cmd,a,0,0)==(i ? PACKAGE_REJECTED : PACKAGE_INPUT));
        assert(value==99 && package_command_kind(cmd)==PACKAGE_NONE);
        assert(!package_command_param_attributes(cmd,param));
        assert(package_command_execute(cmd,b,0,0)==PACKAGE_INPUT);
        package_param_free(&param);
    }
    assert(package_command_free(&cmd)==PACKAGE_OK);
    package_environment_close(&env);
}

typedef struct {
    int64_t key,result;
    int32_t narrow;
    int16_t indicator[2];
    uint16_t length[2],rcode[2];
} Scalar;

static PackageBuffer scalar_out(Scalar *s,int narrow) {
    return (PackageBuffer){narrow ? (void *)&s->narrow : (void *)&s->result,
                           s->indicator,s->length,s->rcode,PACKAGE_SQLT_INT,narrow ? 4u : 8u};
}

static PackageBindId scalar_prepare(PackageCommand *cmd,PackageProfile profile,Scalar *s,int narrow) {
    char sql[161]="begin :p1 := altora.warehouse.free_qty(:p2); end;";
    if (profile==PACKAGE_UTF16LE) {
        // Exercise the short-write wrapper (127 bytes) during both P calls.
        size_t n=strlen(sql);
        memset(sql+n,' ',sizeof(sql)-1-n);
    }
    prepare(cmd,profile,sql,PACKAGE_BLOCK,0);
    const PackageBlockDescription *d=package_command_describe(cmd);
    assert(d && d->count==2);
    assert(!strcmp(d->slots[0].name,"P1") && d->slots[0].direction==PACKAGE_OUT && !d->slots[0].width);
    assert(!strcmp(d->slots[1].name,"P2") && d->slots[1].direction==PACKAGE_IN && !d->slots[1].width);

    *s=(Scalar){.key=INT64_C(4294967297),.result=-17,.narrow=-18,
                .indicator={-1,0},.length={19,8},.rcode={20,21}};
    PackageBuffer input={&s->key,s->indicator+1,s->length+1,s->rcode+1,PACKAGE_SQLT_INT,8};
    PackageBindId out=0,in=0;
    assert(package_command_bind_by_pos(cmd,1,&out,scalar_out(s,narrow))==PACKAGE_OK);
    assert(package_command_bind_by_name(cmd,":p2",&in,input)==PACKAGE_OK);
    assert(in && out && in!=out);
    return out;
}

static void scalar_refusal(PackageCommand *cmd,PackageSession *session,const Scalar *s,
                           PackageStatus expected) {
    Scalar before;
    memcpy(&before,s,sizeof(before));
    assert(package_command_execute(cmd,session,1,PACKAGE_DEFAULT)==expected);
    assert(!memcmp(&before,s,sizeof(before)));
}

static void scalar_call(PackageCommand *cmd,PackageSession *session,Scalar *s,
                        int64_t key,int64_t result,int missing) {
    s->key=key;
    s->rcode[0]=s->rcode[1]=99;
    assert(package_command_execute(cmd,session,1,PACKAGE_DEFAULT)==PACKAGE_OK);
    assert(s->result==result && s->narrow==-18 && !s->rcode[0] && !s->rcode[1]);
    assert(s->indicator[0]==(missing ? -1 : 0) && s->length[0]==(missing ? 0 : 8));
    assert(s->key==key && !s->indicator[1] && s->length[1]==8);
}

static void scalar_assignment(uint16_t port,PackageProfile profile) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL;
    PackageCommand *active=NULL,*pending=NULL;
    Scalar left,right;
    assert(package_environment_create(&env,port,5000,profile)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    assert(package_environment_command(env,&active)==PACKAGE_OK);
    assert(package_environment_command(env,&pending)==PACKAGE_OK);
    scalar_prepare(active,profile,&left,0);
    scalar_call(active,a,&left,1,5,0);
    const PackageBlockDescription *prior=package_command_describe(active);

    // Final P changes only the order of names, then only the directions.
    for (unsigned i=0;i<2;i++) {
        scalar_prepare(pending,profile,&right,1);
        scalar_refusal(pending,b,&right,PACKAGE_INPUT);
        assert(package_command_kind(pending)==PACKAGE_NONE && !package_command_describe(pending));
        scalar_refusal(pending,a,&right,PACKAGE_INPUT);
    }

    PackageBindId out=scalar_prepare(pending,profile,&right,1);
    const PackageBlockDescription *desc=package_command_describe(pending);
    right.length[1]=4;
    scalar_refusal(pending,a,&right,PACKAGE_INPUT);
    right.length[1]=8;
    scalar_refusal(pending,b,&right,PACKAGE_REJECTED);
    diagnostic(pending,"OUT_CAPACITY");
    scalar_refusal(pending,a,&right,PACKAGE_INPUT);
    assert(package_command_describe(pending)==desc);

    // Only P1 gets a new buffer. P2 stays bound by reference on B.
    PackageBindId original=out;
    assert(package_command_bind_by_name(pending,"P1",&out,scalar_out(&right,0))==PACKAGE_OK);
    assert(out==original);
    scalar_call(pending,b,&right,INT64_C(4294967297),INT64_C(4294967296),0);
    diagnostic(pending,"");
    scalar_call(pending,b,&right,2,0,0);
    right.result=-42;
    scalar_call(pending,b,&right,3,-42,1); // NULL leaves the data bytes intact.

    right.key=1;
    right.rcode[0]=right.rcode[1]=77;
    scalar_refusal(pending,b,&right,PACKAGE_TRANSPORT);
    assert(!package_command_describe(pending));
    scalar_refusal(pending,a,&right,PACKAGE_INPUT);
    assert(package_command_describe(active)==prior && left.result==5);
    scalar_call(active,a,&left,INT64_C(4294967297),INT64_C(4294967296),0);
    assert(package_command_free(&pending)==PACKAGE_OK);
    assert(package_command_free(&active)==PACKAGE_OK);
    package_environment_close(&env);
}

static void deferred_output(uint16_t port) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL;
    PackageCommand *cmd=NULL;
    assert(package_environment_create(&env,port,5000,PACKAGE_CP1251)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    assert(package_environment_command(env,&cmd)==PACKAGE_OK);
    prepare(cmd,PACKAGE_CP1251,"begin dbms_output.get_line(:s,:n); end;",PACKAGE_BLOCK,0);
    char text[8]="before";
    int32_t number=42;
    int16_t indicators[2]={-1,-1};
    uint16_t lengths[2]={19,20},rcodes[2]={21,22};
    PackageBuffer s={text,indicators,lengths,rcodes,PACKAGE_SQLT_STR,3};
    PackageBuffer n={&number,indicators+1,lengths+1,rcodes+1,PACKAGE_SQLT_INT,4};
    PackageBindId first=0,last=0;
    assert(package_command_bind_by_pos(cmd,1,&first,s)==PACKAGE_OK);
    assert(package_command_bind_by_pos(cmd,2,&last,n)==PACKAGE_OK);
    assert(package_command_execute(cmd,a,1,0)==PACKAGE_REJECTED);
    diagnostic(cmd,"OUT_CAPACITY");
    assert(package_command_execute(cmd,b,1,0)==PACKAGE_INPUT);
    s.bytes=sizeof(text);
    assert(package_command_bind_by_pos(cmd,1,&first,s)==PACKAGE_OK);
    // The server consumed the line. Its text does not fit the code page.
    assert(package_command_execute(cmd,a,1,0)==PACKAGE_OUTPUT);
    diagnostic(cmd,"");
    assert(package_command_execute(cmd,b,1,0)==PACKAGE_INPUT);
    assert(!memcmp(text,"before\0",sizeof(text)) && number==42);
    assert(indicators[0]==-1 && indicators[1]==-1 && lengths[0]==19 && lengths[1]==20);
    assert(rcodes[0]==21 && rcodes[1]==22);
    assert(package_command_free(&cmd)==PACKAGE_OK);
    package_environment_close(&env);
}

static void owner_loss(uint16_t port,const char *mode,PackageProfile profile) {
    PackageEnvironment *env=NULL;
    PackageSession *a=NULL,*b=NULL;
    PackageCommand *prior=NULL,*pending=NULL;
    Commands good={0},lost={0};
    assert(package_environment_create(&env,port,5000,profile)==PACKAGE_OK);
    assert(package_environment_open(env,&a)==PACKAGE_OK);
    assert(package_environment_open(env,&b)==PACKAGE_OK);
    assert(package_command_create(a,&prior)==PACKAGE_OK);
    prepare(prior,profile,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    assert(package_environment_command(env,&good.query)==PACKAGE_OK);
    assert(package_environment_command(env,&good.ddl)==PACKAGE_OK);
    prepare(good.query,profile,query_sql,PACKAGE_SELECT,0);
    register_columns(&good,profile);
    assert(package_command_execute(good.query,b,0,0)==PACKAGE_OK);
    fetch(good.query,PACKAGE_OK,0,2,2);
    Column saved[8];
    memcpy(saved,good.columns,sizeof(saved));
    prepare(good.ddl,profile,"alter package p compile body",PACKAGE_DDL,PACKAGE_BODY);
    assert(package_command_execute(good.ddl,b,1,0)==PACKAGE_OK);
    assert(package_environment_command(env,&pending)==PACKAGE_OK);
    prepare(pending,profile,query_sql,PACKAGE_SELECT,0);
    PackageParam *param=package_command_param_get(pending,1);
    assert(param && package_command_param_attributes(pending,param));
    PackageCommand *fault=NULL;
    assert(package_environment_command(env,&fault)==PACKAGE_OK);
    unsigned iterations=1;
    if (!strcmp(mode,"owner-G")) {
        char text[257];
        memset(text,' ',228);
        strcpy(text+228,"alter package p compile body");
        prepare(fault,profile,text,PACKAGE_DDL,PACKAGE_BODY);
        assert(package_command_execute(fault,a,1,0)==PACKAGE_TRANSPORT);
    } else if (!strcmp(mode,"owner-F")) {
        iterations=0;
        lost.query=fault;
        prepare(fault,profile,query_sql,PACKAGE_SELECT,0);
        register_columns(&lost,profile);
        assert(package_command_execute(fault,a,0,0)==PACKAGE_OK);
        Column before[8];
        memset(lost.columns,0x55,sizeof(lost.columns));
        memcpy(before,lost.columns,sizeof(before));
        fetch(fault,PACKAGE_PROTOCOL,PACKAGE_FETCH_ERROR,0,0);
        assert(!memcmp(before,lost.columns,sizeof(before)));
        assert(!package_command_param_attributes(fault,lost.param));
        package_param_free(&lost.param);
    } else {
        prepare(fault,profile,block_sql,PACKAGE_BLOCK,0);
        lost.output=17;
        PackageBuffer in={&lost.input,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
        PackageBuffer out={&lost.output,&lost.indicator,NULL,NULL,PACKAGE_SQLT_INT,4};
        PackageBindId id=0;
        assert(package_command_bind_by_pos(fault,1,&lost.bind,in)==PACKAGE_OK);
        assert(package_command_bind_by_pos(fault,2,&id,out)==PACKAGE_OK);
        if (!strncmp(mode,"owner-T-",8)) {
            assert(package_command_execute(fault,a,1,0)==PACKAGE_OK);
            assert(lost.output==3 && !lost.indicator);
            PackageTxResult result=package_session_commit(a);
            PackageStatus expected=!strncmp(mode,"owner-T-eof-",12) ? PACKAGE_TRANSPORT : PACKAGE_PROTOCOL;
            assert(result.status==expected && result.uncertain && !result.code[0]);
            assert(package_command_execute(fault,a,1,0)==PACKAGE_INPUT && lost.output==3);
            assert(package_session_savepoint(a,"keep",4).status==PACKAGE_INPUT);
        } else {
            assert(package_command_execute(fault,a,1,0)==PACKAGE_TRANSPORT);
            assert(lost.output==17 && !lost.indicator);
        }
    }
    assert(package_command_kind(fault)==PACKAGE_NONE && package_command_kind(prior)==PACKAGE_NONE);
    assert(package_command_execute(fault,b,iterations,0)==PACKAGE_INPUT);
    assert(package_command_kind(pending)==PACKAGE_NONE && !package_command_param_attributes(pending,param));
    assert(package_command_execute(pending,b,0,0)==PACKAGE_INPUT);
    assert(package_command_create(a,&lost.block)==PACKAGE_INPUT);
    package_session_close(&a);

    // B's original descriptor, cursor, next row, arrays and warning all survive.
    assert(package_command_param_attributes(good.query,good.param));
    assert(package_command_row_count(good.query)==2 && package_command_rows_fetched(good.query)==2);
    assert(!memcmp(saved,good.columns,sizeof(saved)));
    fetch(good.query,PACKAGE_OK,PACKAGE_NO_DATA,1,3);
    assert(good.columns[4].data[0]==3 && good.columns[7].data[0]==16);
    assert(package_command_close_cursor(good.query)==PACKAGE_OK);
    assert(package_command_part(good.ddl)==PACKAGE_BODY);
    PackageResult warning=package_command_result(good.ddl);
    assert(warning.invalid && warning.line==9 && warning.column==14 && !strcmp(warning.code,"UNKNOWN_NAME"));
    package_param_free(&good.param);
    package_param_free(&param);
    assert(package_command_free(&fault)==PACKAGE_OK);
    assert(package_command_free(&prior)==PACKAGE_OK);
    assert(package_command_free(&pending)==PACKAGE_OK);
    assert(package_command_free(&good.query)==PACKAGE_OK);
    assert(package_command_free(&good.ddl)==PACKAGE_OK);
    package_environment_close(&env);
}

int main(int argc,char **argv) {
    assert(argc==3);
    uint16_t port=(uint16_t)atoi(argv[1]);
    if (!strcmp(argv[2],"tx-cp1251") || !strcmp(argv[2],"tx-utf16le")) {
        transactions(port,!strcmp(argv[2],"tx-utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251);
        return 0;
    }
    if (!strcmp(argv[2],"environment")) {
        environment(port);
        return 0;
    }
    PackageProfile profile=!strcmp(argv[2],"utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251;
    if (!strcmp(argv[2],"scalar-cp1251") || !strcmp(argv[2],"scalar-utf16le")) {
        scalar_assignment(port,!strcmp(argv[2],"scalar-utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251);
        return 0;
    }
    if (!strcmp(argv[2],"defer-output")) {
        deferred_output(port);
        return 0;
    }
    if (!strncmp(argv[2],"commit-refusals-",16)) {
        commit_refusals(port,strstr(argv[2],"utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251);
        return 0;
    }
    if (!strncmp(argv[2],"owner-",6)) {
        owner_loss(port,argv[2],strstr(argv[2],"utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251);
        return 0;
    }
    if (!strcmp(argv[2],"changed")) {
        changed(port);
        return 0;
    }
    if (!strcmp(argv[2],"defer-cp1251") || !strcmp(argv[2],"defer-utf16le")) {
        deferred(port,!strcmp(argv[2],"defer-utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251);
        return 0;
    }
    if (!strcmp(argv[2],"temp-fail")) {
        temporary_failures(port);
        return 0;
    }
    if (!strcmp(argv[2],"temp-cp1251") || !strcmp(argv[2],"temp-utf16le")) {
        temporary(port,!strcmp(argv[2],"temp-utf16le") ? PACKAGE_UTF16LE : PACKAGE_CP1251);
        return 0;
    }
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
    else if (!strcmp(argv[2],"interleaved")) interleaved(session,port);
    else if (!strcmp(argv[2],"reprepare")) reprepare(session);
    else if (!strcmp(argv[2],"refusals")) refusals(session);
    else if (!strcmp(argv[2],"limit") || !strcmp(argv[2],"excess"))
        limits(&session,!strcmp(argv[2],"excess"));
    else if (!strcmp(argv[2],"lost-G") || !strcmp(argv[2],"lost-E") || !strcmp(argv[2],"bad-F"))
        loss(&session,argv[2],port);
    else routing(session,profile);
    package_session_close(&session);
    assert(!session);
    assert(package_command_create(session,&second)==PACKAGE_INPUT && !second);
    assert(package_command_free(&first)==PACKAGE_OK && !first);
    assert(package_command_free(&third)==PACKAGE_OK && !third);
    return 0;
}
