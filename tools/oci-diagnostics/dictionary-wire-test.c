#include "dictionary-wire.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static const char source[]="select line,text from user_source where name='\xd0\xaf'";
static const DictionaryDescription projection={2,{
    {"LINE",DICTIONARY_NUMBER,DICTIONARY_REQUIRED,19,0,8},
    {"TEXT",DICTIONARY_TEXT,DICTIONARY_REQUIRED,0,0,4000}
}};
static const uint8_t prepared[]={
    1,2,3,4,5,6,7,0x88, 1, 2,0,0,0,
    4,'L','I','N','E', 4,'T','E','X','T', 0,0,0,0,
    1,1,19,0,8,0,0,0, 2,1,0,0,0xa0,0x0f,0,0
};
static const uint8_t executed[]={1, 8,7,6,5,4,3,2,0x91};
_Static_assert(sizeof(prepared)==43,"P payload");

typedef struct {
    const char *sql;
    uint32_t size;
    uint8_t op;
    const uint8_t *payload;
    uint32_t length;
    PackageStatus status;
    unsigned requests,closes;
    BlockSession session;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    assert(!peer->closes && op==peer->op);
    peer->op=0;
    peer->requests++;
    if (op=='P') {
        assert(size==peer->size && !memcmp(request,peer->sql,size));
    } else if (op=='E') {
        static const uint8_t zero[4]={0};
        assert(size==12 && !memcmp(request,prepared,8) && !memcmp(request+8,zero,4));
    } else if (op=='F') {
        static const uint8_t limit[]={0,4,0,0};
        assert(size==12 && !memcmp(request,executed+1,8) && !memcmp(request+8,limit,4));
        assert(capacity==4+1024*9);
    } else {
        assert((op=='X' || op=='R') && size==8);
        assert(!memcmp(request,op=='X' ? executed+1 : prepared,8));
    }
    if (peer->status!=PACKAGE_OK) return peer->status;
    // Also exercise a transport reporting a length beyond capacity.
    if (peer->length && peer->length<=capacity) memcpy(reply,peer->payload,peer->length);
    *length=peer->length;
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *peer=context;
    assert(!peer->closes);
    peer->closes++;
    dictionary_disconnect(&peer->session);
}

static PackageWire channel(Peer *peer) {
    static const uint64_t session=11;
    *peer=(Peer){.sql=source,.size=sizeof(source)-1,.op='P',.payload=prepared,
                 .length=sizeof(prepared),.session={peer,&session,"",NULL,NULL}};
    return (PackageWire){peer,exchange,close_channel,&peer->session};
}

static PackageStatus prepare(DictionaryPlan *plan,const PackageWire *wire) {
    return dictionary_prepare(plan,wire,source,sizeof(source)-1,&projection);
}

static void execute(Peer *peer,DictionaryPlan *plan) {
    peer->op='E';
    peer->payload=executed;
    peer->length=sizeof(executed);
    assert(dictionary_execute(plan)==PACKAGE_OK);
    assert(plan->cursor==UINT64_C(0x9102030405060708));
}

static void lifecycle(void) {
    Peer peer;
    PackageWire wire=channel(&peer);
    DictionaryPlan plan={0};
    assert(!dictionary_describe(&plan));
    assert(dictionary_execute(&plan)==PACKAGE_INPUT);
    assert(dictionary_close_cursor(&plan)==PACKAGE_INPUT);
    assert(dictionary_release(&plan)==PACKAGE_INPUT);
    peer.status=PACKAGE_REJECTED;
    assert(prepare(&plan,&wire)==PACKAGE_REJECTED);
    assert(!dictionary_describe(&plan) && !peer.closes);
    peer.status=PACKAGE_OK;
    peer.op='P';
    DictionaryDescription local=projection;
    assert(dictionary_prepare(&plan,&wire,source,sizeof(source)-1,&local)==PACKAGE_OK);
    memset(&local,0,sizeof(local));
    assert(plan.id==UINT64_C(0x8807060504030201) && !plan.cursor);
    assert(prepare(&plan,&wire)==PACKAGE_INPUT);
    const DictionaryDescription *d=dictionary_describe(&plan);
    assert(d && d->count==2 && peer.requests==2);
    const DictionaryColumn *c=d->columns;
    assert(!strcmp(c[0].name,"LINE") && c[0].tag==1 && c[0].nulls==1 &&
           c[0].precision==19 && !c[0].scale && c[0].width==8);
    assert(!strcmp(c[1].name,"TEXT") && c[1].tag==2 && c[1].nulls==1 &&
           !c[1].precision && !c[1].scale && c[1].width==4000);
    execute(&peer,&plan);
    peer.op='X';
    peer.length=0;
    assert(dictionary_close_cursor(&plan)==PACKAGE_OK);
    assert(!plan.cursor && dictionary_describe(&plan)==d && d->count==2);
    assert(dictionary_close_cursor(&plan)==PACKAGE_INPUT);
    execute(&peer,&plan);
    peer.op='R';
    peer.length=0;
    assert(dictionary_release(&plan)==PACKAGE_OK);
    assert(!plan.id && !plan.cursor && !dictionary_describe(&plan));
    assert(dictionary_release(&plan)==PACKAGE_INPUT);
    assert(peer.requests==6 && !peer.closes);
}

static void invalid(uint8_t op,const uint8_t *payload,uint32_t length,PackageStatus status) {
    Peer peer;
    PackageWire wire=channel(&peer);
    DictionaryPlan plan={0};
    if (op!='P') assert(prepare(&plan,&wire)==PACKAGE_OK);
    if (op=='X' || op=='R') execute(&peer,&plan);
    peer.op=op;
    peer.payload=payload;
    peer.length=length;
    peer.status=status;
    PackageStatus actual;
    switch (op) {
        case 'P': actual=prepare(&plan,&wire); break;
        case 'E': actual=dictionary_execute(&plan); break;
        case 'X': actual=dictionary_close_cursor(&plan); break;
        default: actual=dictionary_release(&plan);
    }
    assert(actual==(status==PACKAGE_OK ? PACKAGE_PROTOCOL : status));
    assert(!peer.op && peer.closes==1 && !dictionary_describe(&plan) && !plan.cursor);
    assert(dictionary_release(&plan)==PACKAGE_INPUT);
}

static void bad_replies(void) {
    for (unsigned n=0;n<sizeof(prepared);n++) invalid('P',prepared,n,PACKAGE_OK);
    for (unsigned n=0;n<sizeof(executed);n++) invalid('E',executed,n,PACKAGE_OK);
    invalid('P',prepared,UINT32_MAX,PACKAGE_OK);
    invalid('P',NULL,0,PACKAGE_TRANSPORT);
    invalid('E',NULL,0,PACKAGE_PROTOCOL);
    invalid('X',NULL,0,PACKAGE_TRANSPORT);
    invalid('R',NULL,0,PACKAGE_TRANSPORT);
    invalid('X',executed,1,PACKAGE_OK);
    invalid('R',executed,1,PACKAGE_OK);
    uint8_t bytes[sizeof(prepared)+1]={0};
    memcpy(bytes,prepared,sizeof(prepared));
    invalid('P',bytes,sizeof(bytes),PACKAGE_OK);
    memset(bytes,0,8);
    invalid('P',bytes,sizeof(prepared),PACKAGE_OK);
    // Mutate each field, including high bytes, without changing frame size.
    for (unsigned n=8;n<sizeof(prepared);n++) {
        memcpy(bytes,prepared,sizeof(prepared));
        bytes[n]^=1;
        invalid('P',bytes,sizeof(prepared),PACKAGE_OK);
    }
    memcpy(bytes,executed,sizeof(executed));
    invalid('E',bytes,sizeof(executed)+1,PACKAGE_OK);
    bytes[0]=2;
    invalid('E',bytes,sizeof(executed),PACKAGE_OK);
    bytes[0]=1;
    memset(bytes+1,0,8);
    invalid('E',bytes,sizeof(executed),PACKAGE_OK);
}

static void nullable(void) {
    static const char sql[]="select data_length from sys.all_arguments";
    static const DictionaryDescription args={1,{
        {"DATA_LENGTH",DICTIONARY_NUMBER,DICTIONARY_NULLABLE,19,0,8}
    }};
    uint8_t reply[]={
        1,2,3,4,5,6,7,0x88, 1, 1,0,0,0,
        11,'D','A','T','A','_','L','E','N','G','T','H', 0,0,0,0,
        1,2,19,0,8,0,0,0
    };
    Peer peer;
    PackageWire wire=channel(&peer);
    DictionaryPlan plan={0};
    peer.sql=sql;
    peer.size=sizeof(sql)-1;
    peer.payload=reply;
    peer.length=sizeof(reply);
    assert(dictionary_prepare(&plan,&wire,sql,sizeof(sql)-1,&args)==PACKAGE_OK);
    const DictionaryDescription *d=dictionary_describe(&plan);
    assert(d && d->count==1 && d->columns[0].nulls==2);
    assert(plan.row_width==9 && dictionary_limit(&plan)==1024);
    execute(&peer,&plan);
    assert(dictionary_fetch(&plan,1025)==PACKAGE_INPUT && !dictionary_batch(&plan));
    const uint8_t rows[]={2,0,0,0, 0, 1,16,0,0,0,0,0,0,0};
    peer.op='F';
    peer.payload=rows;
    peer.length=sizeof(rows);
    assert(dictionary_fetch(&plan,1024)==PACKAGE_OK);
    const DictionaryBatch *batch=dictionary_batch(&plan);
    assert(batch && batch->count==2 && batch->cells[0].tag==DICTIONARY_NULL);
    assert(batch->cells[1].tag==DICTIONARY_NUMBER && batch->cells[1].number==16);
    peer.payload=reply;
    peer.op='R';
    peer.length=0;
    assert(dictionary_release(&plan)==PACKAGE_OK);
    reply[30]=1;
    peer.op='P';
    peer.length=sizeof(reply);
    assert(dictionary_prepare(&plan,&wire,sql,sizeof(sql)-1,&args)==PACKAGE_PROTOCOL);
    assert(peer.closes==1 && !dictionary_describe(&plan));
}

static void boundaries(void) {
    Peer peer;
    PackageWire wire=channel(&peer);
    DictionaryPlan plan={0};
    assert(dictionary_prepare(&plan,&wire,source,sizeof(source),&projection)==PACKAGE_INPUT);
    assert(dictionary_prepare(&plan,&wire,source,0,&projection)==PACKAGE_INPUT);
    const char malformed[]="x\xed\xa0\x80";
    assert(dictionary_prepare(&plan,&wire,malformed,sizeof(malformed)-1,&projection)==PACKAGE_INPUT);
    DictionaryDescription d={0};
    assert(dictionary_prepare(&plan,&wire,source,sizeof(source)-1,&d)==PACKAGE_INPUT);
    d.count=33;
    assert(dictionary_prepare(&plan,&wire,source,sizeof(source)-1,&d)==PACKAGE_INPUT);
    assert(!peer.requests && !peer.closes);

    // A projection can repeat columns. All 32 descriptors follow all names.
    static const char sql[]="select "
        "line,line,line,line,line,line,line,line,line,line,line,line,line,line,line,line,"
        "line,line,line,line,line,line,line,line,line,line,line,line,line,line,line,line "
        "from user_source";
    uint8_t reply[17+32*(5+8)]={0};
    memcpy(reply,prepared,13);
    reply[9]=32;
    d.count=32;
    for (unsigned i=0;i<32;i++) {
        d.columns[i]=projection.columns[0];
        memcpy(reply+13+5*i,prepared+13,5);
        memcpy(reply+17+32*5+8*i,prepared+27,8);
    }
    peer.sql=sql;
    peer.size=sizeof(sql)-1;
    peer.payload=reply;
    peer.length=sizeof(reply);
    assert(dictionary_prepare(&plan,&wire,sql,sizeof(sql)-1,&d)==PACKAGE_OK);
    assert(dictionary_describe(&plan)->count==32);
    peer.op='R';
    peer.length=0;
    assert(dictionary_release(&plan)==PACKAGE_OK);
}

int main(void) {
    lifecycle();
    nullable();
    boundaries();
    bad_replies();
    puts("PASS dictionary P/E/F/X/R v12");
    return 0;
}
