#include "package-api-internal.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    uint64_t id;
    BlockSession blocks;
    unsigned exchanges,closes;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    (void)op;
    (void)request;
    (void)size;
    (void)reply;
    (void)capacity;
    (void)length;
    Peer *peer=context;
    peer->exchanges++;
    return PACKAGE_PROTOCOL;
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
}

static void boundaries(PackageCommand *command,unsigned unit) {
    static uint8_t input[2*65537];
    static char utf8[65536];
    memset(input,0,sizeof(input));
    memset(utf8,'a',sizeof(utf8));
    for (size_t i=0;i<=65536;i++) input[i*unit]='a';
    good(command,input,65536*unit,utf8,sizeof(utf8));
    bad(command,input,65537*unit);

    // The same limits after expansion, with fewer than 65536 input units.
    input[65534*unit]=unit==1 ? 0xb8 : 0x51;
    if (unit==2) input[65534*unit+1]=4;
    memcpy(utf8+65534,"\xd1\x91",2);
    good(command,input,65535*unit,utf8,sizeof(utf8));
    bad(command,input,65536*unit);
}

int main(void) {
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
