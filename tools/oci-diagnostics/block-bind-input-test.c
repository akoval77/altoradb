#define _DEFAULT_SOURCE
#include "block-bind.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>

#define ID 8,7,6,5,4,3,2,1
#define PREPARE ID,5,0,0,0,0
#define NUMBER 0,0,0,0
#define TEXT 255,127,0,0

typedef struct {
    BlockBindings bindings;
    PackageWire wire;
    BlockSession session;
    const uint8_t *prepared,*expected;
    uint32_t length,size;
    unsigned calls;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *p=context;
    if (op=='P') {
        assert(capacity>=p->length);
        memcpy(reply,p->prepared,p->length);
        *length=p->length;
    } else {
        assert(op=='E' && p->expected && p->size==size);
        assert(!memcmp(request,p->expected,size));
        ++p->calls;
        // Valid reply with NULL for each OUT or IN OUT.
        const BlockDescription *d=block_describe(&p->bindings.plan);
        unsigned outputs=0;
        for (unsigned i=0;i<d->count;i++) outputs+=d->slots[i].direction!=BLOCK_IN;
        *length=5+outputs;
        assert(*length<=capacity);
        memset(reply,0,*length);
        reply[0]=3;
        reply[1]=(uint8_t)outputs;
    }
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *p=context;
    block_disconnect(&p->session);
}

static void prepare(Peer *p,const uint8_t *payload,uint32_t length,bool wide) {
    static const uint64_t session=11;
    *p=(Peer){.wire={p,exchange,close_channel,&p->session},
              .session={p,&session,"",NULL,NULL},.prepared=payload,.length=length};
    assert(block_bind_prepare(&p->bindings,&p->wire,11,"begin x; end;",13,wide)==PACKAGE_OK);
}

static void bind_at(Peer *p,uint32_t position,BlockBuffer b) {
    BlockDescriptor descriptor=0;
    assert(block_bind_by_pos(&p->bindings,position,&descriptor,b)==PACKAGE_OK);
}

static void execute(Peer *p,const uint8_t *request,uint32_t size) {
    unsigned before=p->calls;
    p->expected=request;
    p->size=size;
    PackageStatus status=block_bind_execute(&p->bindings,&p->wire,11);
    assert(status==(request ? PACKAGE_OK : PACKAGE_INPUT));
    assert(p->calls==before+(request!=NULL));
    assert(block_describe(&p->bindings.plan));
    for (unsigned i=0;i<BLOCK_MAX_SLOTS;i++) assert(!block_output(&p->bindings.plan,i));
}

static void reject(Peer *p) {
    execute(p,NULL,0);
}

static void stock(bool wide) {
    const uint8_t desc[]={PREPARE,3,0,0,0,2,'P','1',2,'P','2',2,'P','3',
                          BLOCK_IN,NUMBER,BLOCK_OUT,NUMBER,BLOCK_OUT,TEXT};
    uint8_t request[]={ID,3,0,0,0,1,1,0,0,0,128,255,255,255,255,2,4,0,0,0,2,11,0,0,0};
    const uint8_t missing[]={ID,3,0,0,0,1,0,2,4,0,0,0,2,11,0,0,0};
    Peer p;
    prepare(&p,desc,sizeof(desc),wide);
    int32_t last=INT32_MIN,id=0;
    int16_t in=0,out=18,status=32;
    uint16_t length=4,text_length=UINT16_MAX;
    static char text[UINT16_MAX];
    unsigned unit=wide ? 2 : 1;
    BlockBuffer str={text,&status,NULL,NULL,BLOCK_SQLT_STR,12*unit};
    bind_at(&p,3,str);
    bind_at(&p,1,(BlockBuffer){&last,&in,&length,NULL,BLOCK_SQLT_INT,4});
    reject(&p); // missing middle slot
    bind_at(&p,2,(BlockBuffer){&id,&out,NULL,NULL,BLOCK_SQLT_INT,4});
    execute(&p,request,sizeof(request));
    length=3;
    reject(&p);
    in=-1;
    execute(&p,missing,sizeof(missing));
    in=-2;
    reject(&p);
    in=1;
    reject(&p);
    in=0;
    length=4;
    last=4;
    memset(request+14,0,8);
    request[14]=4;
    execute(&p,request,sizeof(request));

    str.bytes=13*unit;
    bind_at(&p,3,str);
    request[28]=12;
    execute(&p,request,sizeof(request));
    str.bytes=unit;
    request[28]=0;
    bind_at(&p,3,str);
    execute(&p,request,sizeof(request));
    str.bytes=UINT16_MAX-wide;
    str.type=BLOCK_SQLT_CHR;
    str.length=&text_length;
    request[28]=255;
    request[29]=127;
    bind_at(&p,3,str);
    execute(&p,request,sizeof(request));
    close_channel(&p);
}

static void signed_inputs(bool wide) {
    const uint8_t desc[]={PREPARE,1,0,0,0,1,'N',BLOCK_IN,NUMBER};
    const uint8_t missing[]={ID,1,0,0,0,1,0};
    uint8_t request[22]={ID,1,0,0,0,1,1};
    static const struct {
        int64_t native;
        uint8_t wire[8];
    } values[]={
        {INT64_MIN,           {0,0,0,0,0,0,0,128}},
        {(int64_t)INT32_MIN-1,{255,255,255,127,255,255,255,255}},
        {INT32_MIN,           {0,0,0,128,255,255,255,255}},
        {0,                   {0}},
        {INT32_MAX,           {255,255,255,127,0,0,0,0}},
        {(int64_t)INT32_MAX+1,{0,0,0,128,0,0,0,0}},
        {INT64_MAX,           {255,255,255,255,255,255,255,127}},
        {INT64_C(0x0102030405060708),{8,7,6,5,4,3,2,1}}
    };
    Peer p;
    prepare(&p,desc,sizeof(desc),wide);
    _Alignas(int64_t) uint8_t data[10]={0};
    int16_t indicator=0;
    uint16_t length=8,rcode=99;
    BlockBuffer b={data+1,&indicator,&length,&rcode,BLOCK_SQLT_INT,8};
    BlockDescriptor id=0;
    assert(block_bind_by_name(&p.bindings,":n",&id,b)==PACKAGE_OK && id);
    for (unsigned i=0;i<sizeof(values)/sizeof(*values);i++) {
        memcpy(data+1,&values[i].native,8);
        memcpy(request+14,values[i].wire,8);
        rcode=99;
        execute(&p,request,sizeof(request));
        assert(!rcode && !indicator && length==8);
        assert(!memcmp(data+1,&values[i].native,8));
    }

    // A failed rebind must leave the original live storage in place.
    int32_t other=0;
    BlockDescriptor saved=id;
    BlockBuffer bad={&other,NULL,NULL,NULL,BLOCK_SQLT_INT,3};
    assert(block_bind_by_pos(&p.bindings,1,&id,bad)==PACKAGE_INPUT && id==saved);
    execute(&p,request,sizeof(request));
    length=4;
    rcode=99;
    reject(&p);
    assert(rcode==99);
    indicator=-1;
    execute(&p,missing,sizeof(missing));
    assert(!rcode && length==4 && indicator==-1);
    length=8;
    indicator=-2;
    reject(&p);
    indicator=1;
    reject(&p);
    b.indicator=NULL;
    bind_at(&p,1,b);
    length=7;
    reject(&p);
    length=8;
    execute(&p,request,sizeof(request));
    b.length=NULL;
    bind_at(&p,1,b);
    execute(&p,request,sizeof(request));

    // The four-byte registration must sign-extend from its own span,
    // even with unrelated bytes immediately after the registered input.
    b.bytes=4;
    b.length=&length;
    bind_at(&p,1,b);
    reject(&p); // still 8
    length=4;
    for (unsigned i=2;i<=4;i++) {
        int32_t n=(int32_t)values[i].native;
        memcpy(data+1,&n,4);
        memcpy(request+14,values[i].wire,8);
        execute(&p,request,sizeof(request));
    }
    close_channel(&p);
}

static void null_input(void) {
    // Neither the data nor the supplied length may be touched for NULL.
    void *guard=mmap(NULL,4096,PROT_NONE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    assert(guard!=MAP_FAILED);
    const uint8_t desc[]={PREPARE,2,0,0,0,1,'A',1,'B',BLOCK_IN,NUMBER,BLOCK_IN,TEXT};
    const uint8_t request[]={ID,2,0,0,0,1,0,1,0};
    Peer p;
    prepare(&p,desc,sizeof(desc),false);
    int16_t indicator=-1;
    bind_at(&p,1,(BlockBuffer){guard,&indicator,guard,NULL,BLOCK_SQLT_INT,4});
    bind_at(&p,2,(BlockBuffer){guard,&indicator,guard,NULL,BLOCK_SQLT_CHR,4});
    execute(&p,request,sizeof(request));
    bind_at(&p,1,(BlockBuffer){guard,&indicator,guard,NULL,BLOCK_SQLT_INT,8});
    execute(&p,request,sizeof(request));

    // An rcode would overwrite only the high-address half of the IN data.
    // Reject before dereferencing even the first (protected) indicator.
    uint16_t data[4]={0};
    bind_at(&p,1,(BlockBuffer){data,guard,NULL,NULL,BLOCK_SQLT_INT,8});
    bind_at(&p,2,(BlockBuffer){guard,&indicator,guard,&data[3],BLOCK_SQLT_CHR,4});
    reject(&p);
    close_channel(&p);
    assert(!munmap(guard,4096));
}

static void ranges(void) {
    const uint8_t desc[]={PREPARE,3,0,0,0,1,'A',1,'B',1,'C',
                          BLOCK_IN,NUMBER,BLOCK_IN,NUMBER,BLOCK_IN_OUT,NUMBER};
    const uint8_t request[]={ID,3,0,0,0,1,1,4,0,0,0,0,0,0,0,1,1,4,0,0,0,0,0,0,0,
                             3,1,7,0,0,0,0,0,0,0,4,0,0,0};
    Peer p;
    prepare(&p,desc,sizeof(desc),false);
    int32_t data[]={4,7};
    uint16_t length=4,output_length=4,rcode=0;
    int16_t indicator=0,out=0;
    BlockBuffer in={data,&indicator,&length,NULL,BLOCK_SQLT_INT,4};
    BlockBuffer both={data+1,&out,&output_length,&rcode,BLOCK_SQLT_INT,4};
    bind_at(&p,1,in);
    bind_at(&p,2,in);
    BlockBuffer bad=both;
    bad.data=(void *)(UINTPTR_MAX-2);
    bind_at(&p,3,bad);
    reject(&p);
    bad.data=(char *)data+3;
    bind_at(&p,3,bad);
    reject(&p);
    bad=both;
    bad.indicator=&indicator;
    bind_at(&p,3,bad);
    reject(&p);
    bad=both;
    bad.length=&length;
    bind_at(&p,3,bad);
    reject(&p);
    bad=both;
    bad.rcode=&output_length;
    bind_at(&p,3,bad);
    reject(&p);
    bind_at(&p,3,both);
    bad=in;
    bad.rcode=&length;
    bind_at(&p,2,bad);
    reject(&p);
    bind_at(&p,2,in);
    execute(&p,request,sizeof(request)); // shared read-only data, indicator and length
    close_channel(&p);
}

static const uint8_t one_text[]={PREPARE,1,0,0,0,1,'T',BLOCK_IN,TEXT};

static void text_request(Peer *p,const char *utf8,uint32_t bytes) {
    uint8_t request[18+BLOCK_MAX_TEXT]={ID,1,0,0,0,1,0};
    if (!bytes) {
        execute(p,request,14);
        return;
    }
    assert(bytes<=BLOCK_MAX_TEXT);
    request[13]=2;
    request[14]=(uint8_t)bytes;
    request[15]=(uint8_t)(bytes>>8);
    memcpy(request+18,utf8,bytes);
    execute(p,request,18+bytes);
}

static void text_values(bool wide) {
    Peer p;
    prepare(&p,one_text,sizeof(one_text),wide);
    unsigned unit=wide ? 2 : 1;
    uint8_t data[8]={' '};
    uint16_t length=0;
    BlockBuffer b={data,NULL,&length,NULL,BLOCK_SQLT_CHR,4*unit};
    bind_at(&p,1,b);
    text_request(&p,NULL,0);
    length=unit;
    text_request(&p," ",1);
    length=3*unit;
    data[2*unit]='a';
    reject(&p); // embedded NUL
    length=5*unit;
    reject(&p);
    if (wide) {
        length=3;
        reject(&p);
        memcpy(data,"\x3d\xd8\x00\xde",4);
        length=2;
        reject(&p); // lone high surrogate
        length=4;
        text_request(&p,"\xf0\x9f\x98\x80",4);
        data[1]=0xdc;
        reject(&p); // lone low surrogate
        memcpy(data,"\x51\x04\x36\x04",4);
    } else {
        length=2;
        data[0]=0x98;
        data[1]=1;
        reject(&p);
        memcpy(data,"\xb8\xe6",2);
    }
    text_request(&p,"\xd1\x91\xd0\xb6",4);

    b.type=BLOCK_SQLT_STR;
    bind_at(&p,1,b);
    memset(data+2*unit,0,2*unit);
    text_request(&p,"\xd1\x91\xd0\xb6",4);
    length=unit;
    reject(&p); // no terminator at declared length
    length=3*unit;
    reject(&p); // terminator earlier than declared
    length=4*unit;
    reject(&p);
    b.length=NULL;
    bind_at(&p,1,b);
    memset(data,1,4*unit);
    reject(&p); // no terminator in buffer
    memset(data,0,4*unit);
    text_request(&p,NULL,0);
    data[0]=' ';
    text_request(&p," ",1);
    close_channel(&p);
}

static void expansion(bool wide) {
    Peer p;
    prepare(&p,one_text,sizeof(one_text),wide);
    uint8_t data[32768];
    char expected[32767];
    unsigned unit=wide ? 2 : 1;
    for (unsigned i=0;i<16384;i++) {
        if (wide) memcpy(data+i*unit,"\x51\x04",2);
        else data[i]=0xb8;
        if (i<16383) memcpy(expected+1+2*i,"\xd1\x91",2);
    }
    uint16_t bytes=16384*unit;
    bind_at(&p,1,(BlockBuffer){data,NULL,&bytes,NULL,BLOCK_SQLT_CHR,bytes});
    reject(&p); // 32768 UTF-8 bytes
    data[0]='x';
    if (wide) data[1]=0;
    expected[0]='x';
    text_request(&p,expected,sizeof(expected));
    close_channel(&p);
}

int main(void) {
    stock(false);
    stock(true);
    signed_inputs(false);
    signed_inputs(true);
    null_input();
    ranges();
    text_values(false);
    text_values(true);
    expansion(false);
    expansion(true);
    puts("PASS block scalar inputs and capacities");
    return 0;
}
