#include "package-api-internal.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    uint64_t id;
    BlockSession blocks;
    unsigned exchanges,closes;
    const char *transaction;
    const char *sql;
    const uint8_t *description;
    uint32_t description_bytes;
    const uint8_t *execution;
    uint32_t execution_bytes;
    uint32_t response_bytes;
    PackageStatus response;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    peer->exchanges++;
    if (op=='P') {
        assert(peer->sql && size==strlen(peer->sql) && !memcmp(request,peer->sql,size));
        assert(peer->description && capacity>=peer->description_bytes);
        memcpy(reply,peer->description,peer->description_bytes);
        *length=peer->description_bytes;
        return PACKAGE_OK;
    }
    if (op=='R') {
        assert(size==8 && !memcmp(request,peer->description,8));
        if (peer->response==PACKAGE_REJECTED) peer->blocks.error="PLAN_BUSY";
        *length=0;
        return peer->response;
    }
    if (op=='E') {
        if (peer->execution)
            assert(size==peer->execution_bytes && !memcmp(request,peer->execution,size));
        peer->blocks.error="STALE_PACKAGE";
        return PACKAGE_REJECTED;
    }
    if (peer->transaction) {
        assert(op=='T' && !capacity && size==strlen(peer->transaction));
        assert(!memcmp(request,peer->transaction,size));
        *length=peer->response_bytes;
        return peer->response;
    }
    static const char ddl[]="alter package p compile body";
    assert(op=='G' && size==sizeof(ddl)-1 && !memcmp(request,ddl,size));
    assert(capacity>=2);
    *length=2;
    reply[0]=PACKAGE_BODY;
    reply[1]=0;
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *peer=context;
    peer->id=0;
    peer->closes++;
}

static PackageSession *open_peer(Peer *peer,PackageProfile profile) {
    PackageSession *session=NULL;
    *peer=(Peer){.id=17,.blocks={peer,&peer->id,"",NULL,NULL}};
    PackageWire wire={peer,exchange,close_channel,&peer->blocks};
    assert(package_session_adopt(&session,&wire,0,close_channel)==PACKAGE_INPUT && !session);
    assert(package_session_adopt(&session,&wire,profile,close_channel)==PACKAGE_OK);
    assert(package_session_adopt(&session,&wire,profile,close_channel)==PACKAGE_INPUT);
    return session;
}

static struct {
    PackageCommand *command;
    const char *sql;
    uint32_t length;
    unsigned calls;
} expected;

static PackageStatus accept_sql(PackageCommand *command,const char *sql,uint32_t length) {
    expected.calls++;
    assert(command==expected.command && length==expected.length);
    assert(!memcmp(sql,expected.sql,length));
    return PACKAGE_OK;
}

static void good(PackageCommand *command,const void *text,size_t bytes,
                 const char *utf8,uint32_t length) {
    expected.command=command;
    expected.sql=utf8;
    expected.length=length;
    expected.calls=0;
    assert(package_command_sql(command,text,bytes,accept_sql)==PACKAGE_OK);
    assert(expected.calls==1);
}

static void bad(PackageCommand *command,const void *text,size_t bytes) {
    expected.calls=0;
    assert(package_command_sql(command,text,bytes,accept_sql)==PACKAGE_INPUT);
    assert(!expected.calls);
    assert(package_command_prepare_ex(command,text,bytes,1,PACKAGE_DEFAULT)==PACKAGE_INPUT);
    assert(!package_command_statement_type(command) && !package_command_bind_count(command));
}

static void boundaries(PackageCommand *command,unsigned unit) {
    static uint8_t input[2*65537];
    static char utf8[65536];
    memset(input,0,sizeof(input));
    memset(utf8,'a',sizeof(utf8));
    for (size_t i=0;i<=65536;i++) input[i*unit]='a';
    static const char prefix[]="create package p as end p; -- ";
    for (size_t i=0;i<sizeof(prefix)-1;i++) input[i*unit]=(uint8_t)prefix[i];
    memcpy(utf8,prefix,sizeof(prefix)-1);
    good(command,input,65536*unit,utf8,sizeof(utf8));
    assert(package_command_prepare_ex(command,input,65536*unit,1,0)==PACKAGE_OK);
    assert(package_command_statement_type(command)==5);
    bad(command,input,65537*unit);

    // The same limits after expansion, with fewer than 65536 input units.
    input[65534*unit]=unit==1 ? 0xb8 : 0x51;
    if (unit==2) input[65534*unit+1]=4;
    memcpy(utf8+65534,"\xd1\x91",2);
    good(command,input,65535*unit,utf8,sizeof(utf8));
    assert(package_command_prepare(command,input,65535*unit)==PACKAGE_OK);
    assert(package_command_statement_type(command)==5);
    bad(command,input,65536*unit);
}

static void metadata(PackageCommand *c,uint16_t type,uint32_t count) {
    assert(package_command_statement_type(c)==type);
    assert(package_command_bind_count(c)==count);
}

static void editor(void) {
    static const uint8_t four[]={
        1,0,0,0,0,0,0,0, 5, 0,0,0,0, 4,0,0,0,
        1,'A',1,'B',1,'C',1,'D',
        2,0,0,0,0, 1,0,0,0,0, 1,0,0,0,0, 1,0,0,0,0
    };
    static const uint8_t repeated[]={
        2,0,0,0,0,0,0,0, 5, 0,0,0,0, 1,0,0,0,
        1,'X', 3,0,0,0,0
    };
    static const uint8_t procedures[]={
        3,0,0,0,0,0,0,0, 1, 3,0,0,0,
        11,'S','C','H','E','M','A','_','N','A','M','E',
        11,'O','B','J','E','C','T','_','N','A','M','E',
        14,'P','R','O','C','E','D','U','R','E','_','N','A','M','E',
        0,0,0,0, 2,1,0,0,30,0,0,0, 2,1,0,0,30,0,0,0, 2,1,0,0,30,0,0,0
    };
    Peer p;
    PackageSession *s=open_peer(&p,PACKAGE_CP1251);
    PackageCommand *c=NULL;
    metadata(NULL,0,0);
    assert(package_command_create(s,&c)==PACKAGE_OK);
    metadata(c,0,0);
    const char create[]=" /* ALTER */ CrEaTe package body.p as end p;";
    const char body[]="create or replace package body body.p as end p;";
    const char alter[]=" -- create\r\nALTER package body.p compile body;";
    assert(package_command_prepare_ex(c,create,sizeof(create)-1,1,0)==PACKAGE_OK);
    metadata(c,5,0);
    assert(package_command_part(c)==PACKAGE_SPECIFICATION);
    assert(package_command_prepare(c,body,sizeof(body)-1)==PACKAGE_OK);
    metadata(c,5,0);
    assert(package_command_part(c)==PACKAGE_BODY);
    assert(package_command_prepare(c,alter,sizeof(alter)-1)==PACKAGE_OK);
    metadata(c,7,0);
    assert(package_command_part(c)==PACKAGE_BODY);
    assert(package_command_prepare_ex(c,create,sizeof(create)-1,0,0)==PACKAGE_INPUT);
    metadata(c,0,0);
    assert(!p.exchanges);

    const char block[]=" -- :ignored\r\n begin :a := :b + :c + :d; end; ";
    p.sql=block;
    p.description=four;
    p.description_bytes=sizeof(four);
    assert(package_command_prepare_ex(c,block,sizeof(block)-1,1,PACKAGE_DESCRIBE_ONLY)==PACKAGE_INPUT);
    assert(package_command_prepare_ex(c,block,sizeof(block)-1,2,0)==PACKAGE_INPUT);
    assert(!p.exchanges);
    assert(package_command_prepare_ex(c,block,sizeof(block)-1,1,0)==PACKAGE_OK);
    metadata(c,8,4);
    assert(p.exchanges==1);
    // R wins over an invalid syntax or mode. A refused R preserves metadata.
    p.response=PACKAGE_REJECTED;
    assert(package_command_prepare_ex(c,alter,sizeof(alter)-1,2,1)==PACKAGE_REJECTED);
    metadata(c,8,4);
    PackageBindInfo saved;
    assert(package_command_bind_info(c,1,&saved)==PACKAGE_OK);
    assert(saved.direction==PACKAGE_OUT && saved.name_bytes==1 && saved.name[0]=='A');
    assert(package_command_bind_info(c,5,&saved)==PACKAGE_INPUT && saved.name[0]=='A');
    assert(!strcmp(package_command_result(c).code,"PLAN_BUSY") && p.exchanges==2);
    p.response=PACKAGE_OK;
    assert(package_command_prepare_ex(c,block,sizeof(block)-1,1,1)==PACKAGE_INPUT);
    metadata(c,0,0);
    assert(!package_command_result(c).code[0] && p.exchanges==3);

    const char decl[]="declare k number := 1; begin /* :skip */ :x := :X + k; end;";
    p.sql=decl;
    p.description=repeated;
    p.description_bytes=sizeof(repeated);
    assert(package_command_prepare(c,decl,sizeof(decl)-1)==PACKAGE_OK);
    metadata(c,9,1);
    int32_t value=1;
    int16_t ind=0;
    PackageBuffer buffer={&value,&ind,NULL,NULL,PACKAGE_SQLT_INT,4};
    PackageBindId id=0;
    assert(package_command_bind_by_pos(c,1,&id,buffer)==PACKAGE_OK);
    assert(package_command_execute(c,s,1,0)==PACKAGE_REJECTED);
    metadata(c,0,0);
    assert(!strcmp(package_command_result(c).code,"STALE_PACKAGE") && p.exchanges==5);
    assert(package_command_prepare_ex(c,decl,sizeof(decl)-1,0,0)==PACKAGE_INPUT);
    assert(p.exchanges==6);

    const char query[]="select * from user_procedures order by procedure_name";
    p.sql=query;
    p.description=procedures;
    p.description_bytes=sizeof(procedures);
    assert(package_command_prepare_ex(c,query,sizeof(query)-1,1,0)==PACKAGE_OK);
    metadata(c,1,0);
    assert(package_command_param_count(c)==3 && p.exchanges==7);
    assert(package_command_prepare(c,create,sizeof(create)-1)==PACKAGE_OK);
    metadata(c,5,0);
    assert(p.exchanges==8);
    p.id=0;
    metadata(c,0,0);
    package_session_close(&s);
    metadata(c,0,0);
    assert(package_command_free(&c)==PACKAGE_OK);
}

static unsigned encode(uint8_t *out,const char *ascii,unsigned unit) {
    unsigned n=0;
    do {
        out[n++]=(uint8_t)*ascii;
        if (unit==2) out[n++]=0;
    } while (*ascii++);
    return n;
}

static void no_info(PackageCommand *c,uint32_t position) {
    PackageBindInfo info;
    uint8_t before[sizeof(info)];
    memset(&info,0xa5,sizeof(info));
    memcpy(before,&info,sizeof(info));
    assert(package_command_bind_info(c,position,&info)==PACKAGE_INPUT);
    assert(!memcmp(before,&info,sizeof(info)));
}

static void bind_names(PackageProfile profile) {
    const unsigned unit=profile==PACKAGE_UTF16LE ? 2u : 1u;
    static const char block[]="begin p.f(:Identifier_123456789_123456789,:tx); end;";
    static const char label[]=":iDenTifier_123456789_123456789";
    static const uint8_t description[]={
        1,0,0,0,0,0,0,0, 5, 0,0,0,0, 2,0,0,0,
        30,'I','D','E','N','T','I','F','I','E','R',
        '_','1','2','3','4','5','6','7','8','9','_','1','2','3','4','5','6','7','8','9',
        2,'T','X', PACKAGE_IN,0,0,0,0, PACKAGE_OUT,0xff,0x7f,0,0
    };
    static const uint8_t execution[]={
        1,0,0,0,0,0,0,0, 2,0,0,0,
        PACKAGE_IN,1,7,0,0,0,0,0,0,0, PACKAGE_OUT,16,0,0,0
    };
    Peer p;
    PackageSession *session=open_peer(&p,profile);
    PackageCommand *cmd=NULL;
    assert(package_command_create(session,&cmd)==PACKAGE_OK);
    no_info(NULL,1);
    no_info(cmd,1);
    p.sql=block;
    p.description=description;
    p.description_bytes=sizeof(description);
    p.execution=execution;
    p.execution_bytes=sizeof(execution);
    uint8_t sql[2*sizeof(block)];
    unsigned bytes=encode(sql,block,unit)-unit;
    assert(package_command_prepare(cmd,sql,bytes)==PACKAGE_OK);
    no_info(cmd,0);
    no_info(cmd,3);
    no_info(cmd,UINT32_MAX);
    assert(package_command_bind_info(cmd,1,NULL)==PACKAGE_INPUT);
    PackageBindInfo first,second;
    uint8_t expected[2*(PACKAGE_MAX_NAME+1)];
    unsigned size=encode(expected,"IDENTIFIER_123456789_123456789",unit);
    assert(package_command_bind_info(cmd,1,&first)==PACKAGE_OK);
    assert(first.direction==PACKAGE_IN && !first.width && first.name_bytes==30*unit);
    assert(!memcmp(first.name,expected,size));
    assert(package_command_bind_info(cmd,2,&second)==PACKAGE_OK);
    assert(second.direction==PACKAGE_OUT && second.width==32767 && second.name_bytes==2*unit);
    uint8_t text[34]={0},short_name[6];
    unsigned short_size=encode(short_name,"TX",unit);
    assert(!memcmp(second.name,short_name,short_size));
    int16_t indicator=-1;
    PackageBuffer output={text,&indicator,NULL,NULL,PACKAGE_SQLT_STR,17*unit};
    int32_t other=1,value=3;
    PackageBuffer old={&other,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
    PackageBuffer current={&value,NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
    PackageBindId id=0,out=0;
    assert(package_command_bind_by_text(cmd,second.name,-1,&out,output)==PACKAGE_OK && out);
    assert(package_command_bind_by_pos(cmd,1,&id,old)==PACKAGE_OK && id && id!=out);
    PackageBindId original=id,original_out=out;
    assert(package_command_bind_by_name(cmd,label+1,&id,old)==PACKAGE_OK && id==original);

    // Unaligned, last accessible byte of the exact span belongs to the name.
    _Alignas(uint16_t) uint8_t exact[1+2*PACKAGE_MAX_NAME];
    uint8_t *bare=exact+sizeof(exact)-first.name_bytes;
    memcpy(bare,expected,first.name_bytes);
    assert(package_command_bind_by_text(cmd,bare,first.name_bytes,&id,old)==PACKAGE_OK && id==original);
    _Alignas(uint16_t) uint8_t storage[1+2*(PACKAGE_MAX_NAME+3)];
    uint8_t *name=storage+1;
    int32_t n=(int32_t)encode(name,label,unit);
    assert(n==(int32_t)(32*unit));
    assert(package_command_bind_by_text(cmd,name,n,&id,old)==PACKAGE_OK && id==original);
    assert(package_command_bind_by_text(cmd,name,n-(int32_t)unit,&id,old)==PACKAGE_OK && id==original);
    assert(package_command_bind_by_text(cmd,name,-1,&id,current)==PACKAGE_OK && id==original);
    assert(package_command_bind_by_text(cmd,name,n,&out,old)==PACKAGE_INPUT && out==original_out);
    assert(package_command_bind_by_text(cmd,name,n,NULL,old)==PACKAGE_INPUT);
    assert(package_command_bind_by_text(cmd,NULL,-1,&id,old)==PACKAGE_INPUT);
    assert(package_command_bind_by_text(cmd,name,-2,&id,old)==PACKAGE_INPUT);
    assert(package_command_bind_by_text(cmd,name,0,&id,old)==PACKAGE_INPUT);
    assert(package_command_bind_by_text(cmd,name,INT32_MAX,&id,old)==PACKAGE_INPUT);
    if (unit==2) assert(package_command_bind_by_text(cmd,name,n-1,&id,old)==PACKAGE_INPUT);
    const char *wrong[]={"",":","unknown","::TX","IDENTIFIER_123456789_1234567890",
                         ":IDENTIFIER_123456789_1234567890"};
    for (unsigned i=0;i<sizeof(wrong)/sizeof(*wrong);i++) {
        n=(int32_t)encode(name,wrong[i],unit);
        assert(package_command_bind_by_text(cmd,name,n,&id,old)==PACKAGE_INPUT);
        assert(package_command_bind_by_text(cmd,name,-1,&id,old)==PACKAGE_INPUT);
    }
    // Explicit spans cannot silently truncate at an embedded terminator.
    n=(int32_t)encode(name,label+1,unit);
    name[n]='X';
    assert(package_command_bind_by_text(cmd,name,n+(int32_t)unit,&id,old)==PACKAGE_INPUT);
    name[n]=0;
    assert(package_command_bind_by_text(cmd,name,n+(int32_t)unit,&id,old)==PACKAGE_INPUT);
    n=(int32_t)encode(name,"TX",3-unit);
    assert(package_command_bind_by_text(cmd,name,n,&out,output)==PACKAGE_INPUT);
    n=(int32_t)encode(name,"::TX",unit);
    assert(package_command_bind_by_text(cmd,name,n,&out,output)==PACKAGE_INPUT);
    n=(int32_t)encode(name,"TX",unit);
    name[unit-1]=0x80;
    assert(package_command_bind_by_text(cmd,name,n,&out,output)==PACKAGE_INPUT);
    assert(id==original && out==original_out && value==3 && other==1 && indicator==-1);
    assert(p.exchanges==1);
    value=7;
    assert(package_command_execute(cmd,session,1,0)==PACKAGE_REJECTED);
    no_info(cmd,1);
    assert(!strcmp(package_command_result(cmd).code,"STALE_PACKAGE") && p.exchanges==2);
    assert(value==7 && other==1 && indicator==-1);
    assert(package_command_free(&cmd)==PACKAGE_OK);
    package_session_close(&session);
    assert(first.name_bytes==30*unit && !memcmp(first.name,expected,size));
}

static PackageSession *login(PackageEnvironment *environment,Peer *peer) {
    *peer=(Peer){.id=17,.blocks={peer,&peer->id,"",NULL,NULL}};
    PackageWire wire={peer,exchange,close_channel,&peer->blocks};
    PackageSession *session=NULL;
    assert(package_environment_adopt(environment,&session,&wire,close_channel)==PACKAGE_OK);
    return session;
}

static void environments(void) {
    PackageEnvironment *env=NULL,*other=NULL;
    assert(package_environment_create(&env,0,300,PACKAGE_CP1251)==PACKAGE_INPUT);
    assert(package_environment_create(&env,3456,0,PACKAGE_CP1251)==PACKAGE_INPUT);
    assert(package_environment_create(&env,3456,300,0)==PACKAGE_INPUT && !env);
    assert(package_environment_create(&env,3456,300,PACKAGE_CP1251)==PACKAGE_OK);
    assert(package_environment_create(&env,3456,300,PACKAGE_CP1251)==PACKAGE_INPUT);
    assert(package_environment_create(&other,3456,300,PACKAGE_UTF16LE)==PACKAGE_OK);
    PackageCommand *first=NULL,*pending=NULL,*fixed=NULL,*wide=NULL;
    assert(package_environment_command(env,&first)==PACKAGE_OK);
    assert(package_environment_command(env,&pending)==PACKAGE_OK);
    assert(package_environment_command(other,&first)==PACKAGE_INPUT);
    assert(package_environment_command(other,&wide)==PACKAGE_OK);
    static const char ddl[]="alter package p compile body";
    const size_t n=sizeof(ddl)-1;
    uint8_t units[2*(sizeof(ddl)-1)]={0};
    for (size_t i=0;i<n;i++) units[2*i]=(uint8_t)ddl[i];
    Peer a,b,c,d;
    PackageSession *foreign=login(other,&d);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_INPUT);
    assert(package_command_prepare(wide,ddl,n)==PACKAGE_INPUT);
    assert(package_command_prepare(wide,units,sizeof(units))==PACKAGE_OK);

    PackageSession *one=login(env,&a);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_OK);
    assert(package_command_create(one,&fixed)==PACKAGE_OK);
    assert(package_command_prepare(fixed,ddl,n)==PACKAGE_OK);
    PackageSession *two=login(env,&b);
    assert(package_command_execute(first,two,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(first,foreign,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(first,one,1,0)==PACKAGE_OK);
    assert(package_command_execute(wide,foreign,1,0)==PACKAGE_OK);
    assert(a.exchanges==1 && !b.exchanges && d.exchanges==1);

    // Both environments have the same port and all logins the same ID.
    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    assert(package_command_part(pending)==PACKAGE_BODY);
    metadata(pending,7,0);
    assert(package_environment_end(env,&foreign)==PACKAGE_INPUT && foreign);
    assert(package_environment_end(other,&foreign)==PACKAGE_OK && !foreign);
    assert(package_command_kind(wide)==PACKAGE_NONE && d.closes==1);
    assert(package_command_kind(pending)==PACKAGE_DDL);
    assert(package_command_execute(pending,one,0,0)==PACKAGE_INPUT);
    PackageSession *three=login(env,&c);
    assert(package_command_kind(pending)==PACKAGE_NONE);
    metadata(pending,0,0);
    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    package_session_close(&three);
    assert(!three && c.closes==1 && package_command_kind(pending)==PACKAGE_NONE);
    assert(package_command_kind(first)==PACKAGE_DDL && package_command_kind(fixed)==PACKAGE_DDL);

    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    assert(package_environment_end(env,&one)==PACKAGE_OK && !one);
    assert(a.closes==1 && package_command_kind(first)==PACKAGE_NONE);
    assert(package_command_kind(fixed)==PACKAGE_NONE && package_command_kind(pending)==PACKAGE_NONE);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_OK); // only B
    assert(package_command_execute(first,two,1,0)==PACKAGE_OK);
    assert(b.exchanges==1);
    one=login(env,&a); // even reusing the same wire context cannot revive a handle
    assert(package_command_execute(first,one,1,0)==PACKAGE_INPUT);
    assert(package_command_prepare(fixed,ddl,n)==PACKAGE_INPUT);
    assert(package_command_execute(fixed,one,1,0)==PACKAGE_INPUT);
    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    assert(!a.exchanges && b.exchanges==1);
    package_environment_close(&env);
    assert(!env && a.closes==1 && b.closes==1);
    assert(package_command_kind(first)==PACKAGE_NONE && package_command_kind(pending)==PACKAGE_NONE);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_INPUT);
    package_environment_close(&env);
    assert(package_command_free(&first)==PACKAGE_OK);
    assert(package_command_free(&fixed)==PACKAGE_OK);
    assert(package_command_free(&pending)==PACKAGE_OK);
    assert(package_command_free(&wide)==PACKAGE_OK);
    package_environment_close(&other);
}

static void no_transaction(PackageSession *session) {
    PackageTxResult results[]={
        package_session_commit(session),
        package_session_rollback(session),
        package_session_savepoint(session,"X",1),
        package_session_rollback_to(session,"X",1)
    };
    for (size_t i=0;i<sizeof(results)/sizeof(results[0]);i++) {
        assert(results[i].status==PACKAGE_INPUT && !results[i].code[0] && !results[i].uncertain);
    }
}

static void transactions(void) {
    no_transaction(NULL);
    Peer peer;
    PackageSession *s=open_peer(&peer,PACKAGE_CP1251);
    PackageCommand *ddl=NULL;
    assert(package_command_create(s,&ddl)==PACKAGE_OK);
    static const char sql[]="alter package p compile body";
    assert(package_command_prepare(ddl,sql,sizeof(sql)-1)==PACKAGE_OK);
    assert(package_command_execute(ddl,s,1,0)==PACKAGE_OK);
    metadata(ddl,7,0);
    assert(package_command_result(ddl).part==PACKAGE_BODY);
    peer.transaction="commit";
    peer.response=PACKAGE_REJECTED;
    peer.blocks.error="JOURNAL_SYNC_FAILED";
    PackageTxResult failed=package_session_commit(s);
    assert(failed.status==PACKAGE_REJECTED && failed.uncertain);
    assert(!strcmp(failed.code,"JOURNAL_SYNC_FAILED"));
    metadata(ddl,7,0);
    assert(package_command_result(ddl).part==PACKAGE_BODY);
    assert(peer.exchanges==2 && !peer.closes);
    package_session_close(&s);
    assert(package_command_free(&ddl)==PACKAGE_OK);

    s=open_peer(&peer,PACKAGE_UTF16LE);
    peer.transaction="rollback";
    // A faulty transport reports success with data despite zero capacity.
    peer.response_bytes=1;
    PackageTxResult malformed=package_session_rollback(s);
    assert(malformed.status==PACKAGE_PROTOCOL && malformed.uncertain && !malformed.code[0]);
    no_transaction(s);
    assert(peer.exchanges==1 && peer.closes==1);
    package_session_close(&s);

    s=open_peer(&peer,PACKAGE_CP1251);
    peer.id=0;
    no_transaction(s);
    assert(!peer.exchanges);
    package_session_close(&s);
}

int main(void) {
    bind_names(PACKAGE_CP1251);
    bind_names(PACKAGE_UTF16LE);
    editor();
    transactions();
    environments();
    Peer first,second;
    PackageSession *cp=open_peer(&first,PACKAGE_CP1251);
    PackageSession *wide=open_peer(&second,PACKAGE_UTF16LE);
    PackageCommand *a=NULL,*b=NULL,*c=NULL;
    assert(package_command_create(cp,&a)==PACKAGE_OK);
    assert(package_command_create(wide,&b)==PACKAGE_OK);
    assert(package_command_create(wide,&a)==PACKAGE_INPUT);
    assert(package_command_create(cp,&c)==PACKAGE_OK && c!=a);

    static const char text[]="  /* \xd1\x91\xd0\xb6 */\r\n begin null; end;  ";
    static const char narrow[]="  /* \xb8\xe6 */\r\n begin null; end;  ";
    static const uint8_t units[]={
        ' ',0,' ',0,'/',0,'*',0,' ',0,0x51,4,0x36,4,' ',0,'*',0,'/',0,13,0,10,0,
        ' ',0,'b',0,'e',0,'g',0,'i',0,'n',0,' ',0,'n',0,'u',0,'l',0,'l',0,
        ';',0,' ',0,'e',0,'n',0,'d',0,';',0,' ',0,' ',0
    };
    good(a,narrow,sizeof(narrow)-1,text,sizeof(text)-1);
    good(b,units,sizeof(units),text,sizeof(text)-1);
    good(b,(uint8_t[]){0x3d,0xd8,0,0xde},4,"\xf0\x9f\x98\x80",4);
    good(c,narrow,sizeof(narrow)-1,text,sizeof(text)-1);
    bad(NULL,narrow,sizeof(narrow)-1);
    bad(a,NULL,1);
    bad(a,narrow,SIZE_MAX);
    bad(a,narrow,0);
    bad(a,narrow,sizeof(narrow));
    bad(a,"x\0y",3);
    bad(a,"x\x98",2);
    bad(b,units,0);
    bad(b,units,sizeof(units)-1);
    bad(b,(uint8_t[]){'x',0,0,0,'y',0},6);
    bad(b,(uint8_t[]){0x3d,0xd8},2);
    bad(b,(uint8_t[]){0,0xde},2);
    bad(b,(uint8_t[]){0x3d,0xd8,'x',0},4);
    boundaries(a,1);
    boundaries(b,2);

    assert(package_command_free(&a)==PACKAGE_OK && !a);
    package_session_close(&cp);
    assert(!cp && first.closes==1 && !first.exchanges);
    bad(c,narrow,sizeof(narrow)-1);
    assert(package_command_free(&c)==PACKAGE_OK && !c);
    good(b,units,sizeof(units),text,sizeof(text)-1);
    second.id=0;
    bad(b,units,sizeof(units));
    assert(package_command_create(wide,&a)==PACKAGE_INPUT && !a);
    package_session_close(&wide);
    package_session_close(&wide);
    assert(second.closes==1 && !second.exchanges);
    assert(package_command_free(&b)==PACKAGE_OK && !b);
    puts("PASS API SQL profiles and session lifetime");
    return 0;
}
