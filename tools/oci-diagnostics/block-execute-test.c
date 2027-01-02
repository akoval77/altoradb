#include "block-wire.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

#define PLAN_ID 1,2,3,4,5,6,7,0x88
static const uint8_t stock[]={
    PLAN_ID, 5,0,0,0,0,3,0,0,0, 2,'P','1',2,'P','2',2,'P','3',
    1,0,0,0,0, 2,0,0,0,0, 2,0xff,0x7f,0,0
};
static const uint8_t four[]={
    PLAN_ID,3,0,0,0, 1,1,4,0,0,0,0,0,0,0, 2,8,0,0,0, 2,16,0,0,0
};
static const uint8_t missing[]={
    PLAN_ID,3,0,0,0, 1,0, 2,8,0,0,0, 2,16,0,0,0
};
static const uint8_t found[]={3,2,0,0,0, 1,3,0,0,0,0,0,0,0, 2,2,0,0,0,0xd1,0x91};
_Static_assert(sizeof(four)==32 && sizeof(missing)==24,"E payload");

typedef struct {
    BlockPlan plan;
    PackageWire wire;
    const uint8_t *request,*reply;
    uint32_t size,length,capacity;
    PackageStatus status;
    BlockSession blocks;
    unsigned calls,closes;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *p=context;
    assert(!p->closes);
    if (op=='E') {
        ++p->calls;
        for (unsigned i=0;i<32;i++) assert(!block_output(&p->plan,i));
        assert(size==p->size && capacity==p->capacity);
        if (p->request) assert(!memcmp(request,p->request,size));
        if (p->status==PACKAGE_REJECTED) p->blocks.error="OUT_CAPACITY";
        if (p->status!=PACKAGE_OK) return p->status;
    } else assert(op=='P');
    if (p->length<=capacity) memcpy(reply,p->reply,p->length);
    *length=p->length;
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *p=context;
    ++p->closes;
    block_disconnect(&p->blocks);
}

static void prepare(Peer *p,const uint8_t *payload,uint32_t length) {
    static const uint64_t session=11;
    *p=(Peer){.wire={p,exchange,close_channel,&p->blocks},
              .blocks={p,&session,"",NULL,NULL},.reply=payload,.length=length};
    assert(block_prepare(&p->plan,&p->wire,11,"begin x; end;",13)==PACKAGE_OK);
}

static PackageStatus run(Peer *p,const BlockBind *binds) {
    return block_execute(&p->plan,&p->wire,11,binds,p->plan.description.count);
}

static void prepare_stock(Peer *p) {
    prepare(p,stock,sizeof(stock));
    p->request=four;
    p->size=sizeof(four);
    p->capacity=5+9+5+16;
    p->reply=found;
    p->length=sizeof(found);
}

static void stock_calls(void) {
    Peer p;
    prepare_stock(&p);
    char out[16];
    BlockBind b[]={ {.input={.tag=BLOCK_NUMBER,.number=4}}, {.capacity=8},
                    {.capacity=16,.output=out} };
    assert(run(&p,b)==PACKAGE_OK);
    const BlockValue *n=block_output(&p.plan,1),*s=block_output(&p.plan,2);
    assert(!block_output(&p.plan,0) && !block_output(&p.plan,3));
    assert(n && n->tag==BLOCK_NUMBER && n->number==3);
    assert(s && s->tag==BLOCK_TEXT && s->length==2 && !memcmp(s->text,"\xd1\x91",2));

    uint8_t short_request[sizeof(four)];
    memcpy(short_request,four,sizeof(four));
    short_request[28]=1;
    p.request=short_request;
    b[2].capacity=1;
    p.capacity-=15;
    p.status=PACKAGE_REJECTED;
    assert(run(&p,b)==PACKAGE_REJECTED && !strcmp(p.blocks.error,"OUT_CAPACITY"));
    assert(!block_output(&p.plan,1) && !block_output(&p.plan,2) && p.calls==2);

    p.request=missing;
    p.size=sizeof(missing);
    b[0].input=(BlockValue){0};
    b[2].capacity=16;
    p.capacity+=15;
    p.status=PACKAGE_OK;
    p.reply=(uint8_t[]){3,2,0,0,0, 0,0};
    p.length=7;
    assert(run(&p,b)==PACKAGE_OK);
    assert(block_output(&p.plan,1)->tag==BLOCK_NULL && block_output(&p.plan,2)->tag==BLOCK_NULL);
    p.reply=(uint8_t[]){3,2,0,0,0, 1,0,0,0,0,0,0,0,0, 2,0,0,0,0};
    p.length=19;
    assert(run(&p,b)==PACKAGE_OK);
    n=block_output(&p.plan,1);
    s=block_output(&p.plan,2);
    assert(n && s && n->tag==BLOCK_NUMBER && !n->number && s->tag==BLOCK_TEXT && !s->length);

    b[0].input=(BlockValue){.tag=BLOCK_TEXT,.text="x",.length=1};
    assert(run(&p,b)==PACKAGE_INPUT);
    assert(!block_output(&p.plan,1) && !block_output(&p.plan,2));
    b[0].input=(BlockValue){0};
    assert(block_execute(&p.plan,&p.wire,11,b,2)==PACKAGE_INPUT);
    assert(block_execute(&p.plan,&p.wire,11,NULL,3)==PACKAGE_INPUT);
    assert(block_execute(&p.plan,&p.wire,22,b,3)==PACKAGE_INPUT);
    b[1].capacity=3;
    assert(run(&p,b)==PACKAGE_INPUT);
    b[1].capacity=4;
    b[2].output=NULL;
    assert(run(&p,b)==PACKAGE_INPUT);
    assert(p.calls==4 && !p.closes);
}

static void malformed(const uint8_t *reply,uint32_t length) {
    Peer p;
    prepare_stock(&p);
    char out[16]="unchanged";
    BlockBind b[]={ {.input={.tag=BLOCK_NUMBER,.number=4}}, {.capacity=8},
                    {.capacity=16,.output=out} };
    p.reply=reply;
    p.length=length;
    assert(run(&p,b)==PACKAGE_PROTOCOL && p.calls==1 && p.closes==1);
    assert(!block_output(&p.plan,1) && !block_output(&p.plan,2));
    assert(!memcmp(out,"unchanged",9) && !block_describe(&p.plan));
    assert(run(&p,b)==PACKAGE_INPUT);
}

static void bad_replies(void) {
    for (unsigned n=0;n<sizeof(found);n++) malformed(found,n);
    malformed(found,UINT32_MAX);
    uint8_t copy[sizeof(found)+1]={0};
    memcpy(copy,found,sizeof(found));
    malformed(copy,sizeof(copy)); // Extra NULL after both outputs.
    const uint8_t changes[][2]={
        {0,2},{1,1},{1,3},{4,1},{5,2},{14,1},{14,3},{15,17},{18,1},{19,0},{20,0xff}
    };
    for (unsigned i=0;i<sizeof(changes)/sizeof(*changes);i++) {
        memcpy(copy,found,sizeof(found));
        copy[changes[i][0]]=changes[i][1];
        malformed(copy,sizeof(found));
    }
    // NULL in slot 2 leaves enough frame space to overrun the text capacity.
    uint8_t excess[11+17]={3,2,0,0,0,0,2,17,0,0,0};
    memset(excess+11,'x',17);
    malformed(excess,sizeof(excess));
}

static void numbers(void) {
    const uint8_t desc[]={PLAN_ID,5,0,0,0,0,1,0,0,0, 1,'N', 3,0,0,0,0};
    const struct { int64_t n; uint8_t bytes[8]; unsigned width; } cases[]={
        {INT32_MAX,{255,255,255,127},4},
        {INT32_MIN,{0,0,0,128,255,255,255,255},4},
        {(int64_t)INT32_MAX+1,{0,0,0,128},8},
        {(int64_t)INT32_MIN-1,{255,255,255,127,255,255,255,255},8},
        {INT64_MAX,{255,255,255,255,255,255,255,127},8},
        {INT64_MIN,{0,0,0,0,0,0,0,128},8}
    };
    for (unsigned i=0;i<sizeof(cases)/sizeof(*cases);i++) {
        Peer p;
        prepare(&p,desc,sizeof(desc));
        uint8_t request[26]={PLAN_ID,1,0,0,0,3,1};
        uint8_t reply[14]={3,1,0,0,0,1};
        memcpy(request+14,cases[i].bytes,8);
        memcpy(reply+6,cases[i].bytes,8);
        request[22]=(uint8_t)cases[i].width;
        p.request=request;
        p.size=sizeof(request);
        p.reply=reply;
        p.capacity=p.length=sizeof(reply);
        BlockBind b={.input={.tag=BLOCK_NUMBER,.number=cases[i].n},.capacity=cases[i].width};
        assert(run(&p,&b)==PACKAGE_OK && block_output(&p.plan,0)->number==cases[i].n);
        --b.capacity;
        assert(run(&p,&b)==PACKAGE_INPUT && !block_output(&p.plan,0) && p.calls==1);
        if (cases[i].width==8) {
            b.input.number=0;
            memset(request+14,0,8);
            request[22]=7;
            assert(run(&p,&b)==PACKAGE_PROTOCOL && p.closes==1);
        }
    }
}

static void mixed_numbers(void) {
    Peer p;
    const uint8_t desc[]={PLAN_ID,5,0,0,0,0,2,0,0,0,1,'A',1,'B',
                          BLOCK_IN_OUT,0,0,0,0,BLOCK_OUT,0,0,0,0};
    const uint8_t request[]={PLAN_ID,2,0,0,0,3,0,8,0,0,0,2,4,0,0,0};
    const uint8_t reply[]={3,2,0,0,0,1,0,0,0,0,0,0,0,128,1,255,255,255,127,255,255,255,255};
    prepare(&p,desc,sizeof(desc));
    BlockBind b[]={{.capacity=8},{.capacity=4}};
    p.request=request;
    p.size=sizeof(request);
    p.reply=reply;
    p.capacity=p.length=sizeof(reply);
    p.status=PACKAGE_REJECTED;
    assert(run(&p,b)==PACKAGE_REJECTED && !strcmp(p.blocks.error,"OUT_CAPACITY"));
    assert(p.calls==1 && !p.closes && !block_output(&p.plan,0) && !block_output(&p.plan,1));

    // The reply needs eight bytes for INT32_MIN-1. Accept it only after
    // an explicit capacity change on B, then check the same result at 4.
    uint8_t larger[sizeof(request)];
    memcpy(larger,request,sizeof(request));
    larger[sizeof(larger)-4]=8;
    p.status=PACKAGE_OK;
    p.request=larger;
    b[1].capacity=8;
    assert(run(&p,b)==PACKAGE_OK && p.calls==2);
    assert(block_output(&p.plan,0)->number==INT64_MIN);
    assert(block_output(&p.plan,1)->number==(int64_t)INT32_MIN-1);
    b[1].capacity=4;
    p.request=request;
    assert(run(&p,b)==PACKAGE_PROTOCOL && p.calls==3 && p.closes==1);
    assert(!block_output(&p.plan,0) && !block_output(&p.plan,1));
}

static void text_values(void) {
    Peer p;
    const uint8_t desc[]={PLAN_ID,5,0,0,0,0,1,0,0,0, 1,'S', 3,255,127,0,0};
    prepare(&p,desc,sizeof(desc));
    const uint8_t request[]={PLAN_ID,1,0,0,0,3,2,2,0,0,0,0xd1,0x91,2,0,0,0};
    const uint8_t empty[]={PLAN_ID,1,0,0,0,3,0,2,0,0,0};
    p.request=request;
    p.size=sizeof(request);
    p.reply=(uint8_t[]){3,1,0,0,0,2,2,0,0,0,'o','k'};
    p.capacity=p.length=12;
    char out[2];
    BlockBind b={.input={.tag=BLOCK_TEXT,.text="\xd1\x91",.length=2},.capacity=2,.output=out};
    assert(run(&p,&b)==PACKAGE_OK && !memcmp(out,"ok",2));
    p.request=empty;
    p.size=sizeof(empty);
    b.input.length=0;
    assert(run(&p,&b)==PACKAGE_OK);
    b.input.length=2;
    b.input.text="a\0";
    assert(run(&p,&b)==PACKAGE_INPUT);
    b.input.text="\xc0\x80";
    assert(run(&p,&b)==PACKAGE_INPUT);
    b.input.text="ab";
    b.capacity=1;
    assert(run(&p,&b)==PACKAGE_INPUT);
    b.input.length=32768;
    assert(run(&p,&b)==PACKAGE_INPUT);
    assert(p.calls==2 && !p.closes && !block_output(&p.plan,0));
}

static void frame_limits(uint8_t direction) {
    enum { LIMIT=(1<<20)-9 };
    static char data[32][32767];
    memset(data,'x',sizeof(data));
    uint8_t desc[17+32*(4+5)]={PLAN_ID,5,0,0,0,0,32};
    BlockBind b[32]={0};
    for (unsigned i=0;i<32;i++) {
        uint8_t *name=desc+17+i*4;
        name[0]=3;
        name[1]='X';
        name[2]=(uint8_t)('0'+i/10);
        name[3]=(uint8_t)('0'+i%10);
        uint8_t *slot=desc+17+32*4+i*5;
        slot[0]=direction;
        slot[1]=255;
        slot[2]=127;
        if (direction==BLOCK_IN) {
            b[i].input=(BlockValue){.tag=BLOCK_TEXT,.text=data[i],.length=32767};
        } else {
            b[i].output=data[i];
            b[i].capacity=32767;
        }
    }
    Peer p;
    prepare(&p,desc,sizeof(desc));
    uint8_t reply[37]={3,0};
    p.reply=reply;
    assert(run(&p,b)==PACKAGE_INPUT);
    if (direction==BLOCK_IN) {
        b[31].input.length=LIMIT-12-32*6-31*32767;
        p.size=LIMIT;
        p.capacity=p.length=5;
    } else {
        b[31].capacity=LIMIT-5-32*5-31*32767;
        p.size=12+32*5;
        p.capacity=LIMIT;
        p.length=37;
        reply[1]=32;
    }
    assert(run(&p,b)==PACKAGE_OK);
    if (direction==BLOCK_IN) ++b[31].input.length;
    else ++b[31].capacity;
    assert(run(&p,b)==PACKAGE_INPUT && p.calls==1 && !p.closes);
}

static void no_slots(void) {
    Peer p;
    const uint8_t desc[]={PLAN_ID,5,0,0,0,0,0,0,0,0};
    prepare(&p,desc,sizeof(desc));
    p.request=(uint8_t[]){PLAN_ID,0,0,0,0};
    p.size=12;
    p.reply=(uint8_t[]){3,0,0,0,0};
    p.capacity=p.length=5;
    assert(run(&p,NULL)==PACKAGE_OK && !block_output(&p.plan,0));
    p.status=PACKAGE_TRANSPORT;
    assert(run(&p,NULL)==PACKAGE_TRANSPORT && p.calls==2 && p.closes==1);
    assert(run(&p,NULL)==PACKAGE_INPUT && !block_describe(&p.plan));
}

static void atomic_outputs(void) {
    Peer p;
    const uint8_t desc[]={PLAN_ID,5,0,0,0,0,2,0,0,0,1,'S',1,'N',
                          2,255,127,0,0,2,0,0,0,0};
    prepare(&p,desc,sizeof(desc));
    p.request=(uint8_t[]){PLAN_ID,2,0,0,0,2,2,0,0,0,2,4,0,0,0};
    p.size=22;
    p.reply=(uint8_t[]){3,2,0,0,0,2,2,0,0,0,'o','k',1,0,0,0,0,0,0,0,0};
    p.capacity=p.length=21;
    char out[2]={0};
    BlockBind b[]={{.capacity=2,.output=out},{.capacity=4}};
    assert(run(&p,b)==PACKAGE_OK && !memcmp(out,"ok",2));
    memset(out,'x',2);
    --p.length;
    assert(run(&p,b)==PACKAGE_PROTOCOL && p.calls==2 && p.closes==1);
    assert(!block_output(&p.plan,0) && !block_output(&p.plan,1) && !memcmp(out,"xx",2));
}

int main(void) {
    no_slots();
    atomic_outputs();
    stock_calls();
    bad_replies();
    numbers();
    mixed_numbers();
    text_values();
    frame_limits(BLOCK_IN);
    frame_limits(BLOCK_OUT);
    puts("PASS block E v12");
    return 0;
}
