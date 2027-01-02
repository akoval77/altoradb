#include "block-bind.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

#define ID 1,0,0,0,0,0,0,0
#define NUMBER 0,0,0,0
#define TEXT 255,127,0,0
#define RESULT 3,2,0,0,0
#define THREE 1,3,0,0,0,0,0,0,0

static const uint8_t stock[]={
    ID,5,0,0,0,0,3,0,0,0,2,'P','1',2,'P','2',2,'P','3',
    BLOCK_IN,NUMBER,BLOCK_OUT,NUMBER,BLOCK_OUT,TEXT
};
static const uint8_t found[]={RESULT,THREE,2,12,0,0,0,
    0xd0,0xbd,0xd0,0xb0,0xd0,0xb9,0xd0,0xb4,0xd0,0xb5,0xd0,0xbd};
static const uint8_t narrow[]={0xed,0xe0,0xe9,0xe4,0xe5,0xed};
static const uint8_t wide_text[]={0x3d,4,0x30,4,0x39,4,0x34,4,0x35,4,0x3d,4};
static const uint8_t emoji[]={RESULT,THREE,2,4,0,0,0,0xf0,0x9f,0x98,0x80};
static const uint8_t empty[]={RESULT,THREE,2,0,0,0,0};
static const uint8_t missing[]={RESULT,0,0};

typedef struct {
    BlockBindings bindings;
    PackageWire wire;
    BlockSession session;
    const uint8_t *prepared,*request,*reply;
    uint32_t prepared_size,size,length;
    PackageStatus status;
    const char *code;
    unsigned calls,closes;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *p=context;
    assert(!p->closes);
    if (op=='P') {
        assert(p->prepared_size<=capacity);
        memcpy(reply,p->prepared,p->prepared_size);
        *length=p->prepared_size;
    } else {
        assert(op=='E' && size==p->size && !memcmp(request,p->request,size));
        ++p->calls;
        if (p->status==PACKAGE_REJECTED) p->session.error=p->code;
        if (p->status!=PACKAGE_OK) return p->status;
        assert(p->length<=capacity);
        memcpy(reply,p->reply,p->length);
        *length=p->length;
    }
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *p=context;
    assert(!p->closes);
    ++p->closes;
    block_disconnect(&p->session);
}

static void prepare(Peer *p,const uint8_t *payload,uint32_t length,bool wide) {
    static const uint64_t session=11;
    *p=(Peer){.wire={p,exchange,close_channel,&p->session},
              .session={p,&session,"",NULL,NULL},.prepared=payload,.prepared_size=length};
    assert(block_bind_prepare(&p->bindings,&p->wire,11,"begin x; end;",13,wide)==PACKAGE_OK);
}

static void bind_at(Peer *p,unsigned position,BlockBuffer b) {
    BlockDescriptor descriptor=0;
    assert(block_bind_by_pos(&p->bindings,position,&descriptor,b)==PACKAGE_OK);
}

static void execute(Peer *p,PackageStatus expected) {
    unsigned before=p->calls;
    assert(block_bind_execute(&p->bindings,&p->wire,11)==expected);
    assert(p->calls==before+(expected!=PACKAGE_INPUT));
    for (unsigned i=0;i<BLOCK_MAX_SLOTS;i++) {
        assert(!block_output(&p->bindings.plan,i));
        assert(!p->bindings.plan.outputs[i].text);
    }
}

typedef struct {
    int32_t last,id;
    int16_t indicator[3];
    uint16_t length[3],rcode[3];
    uint8_t text[32];
} App;

static void reset(App *a) {
    memset(a,0x55,sizeof(*a));
    a->last=4;
    a->indicator[0]=0;
    a->length[0]=4;
}

static void bind_text(Peer *p,App *a,uint16_t type,unsigned bytes) {
    bind_at(p,3,(BlockBuffer){a->text,&a->indicator[2],&a->length[2],&a->rcode[2],type,bytes});
}

static void setup(Peer *p,App *a,bool wide) {
    prepare(p,stock,sizeof(stock),wide);
    reset(a);
    bind_text(p,a,BLOCK_SQLT_STR,wide ? 26 : 13);
    bind_at(p,1,(BlockBuffer){&a->last,a->indicator,a->length,a->rcode,BLOCK_SQLT_INT,4});
    bind_at(p,2,(BlockBuffer){&a->id,a->indicator+1,a->length+1,a->rcode+1,BLOCK_SQLT_INT,4});
}

static void run(Peer *p,App *a,uint8_t capacity,const uint8_t *reply,uint32_t size,
                PackageStatus expected) {
    const uint8_t request[]={ID,3,0,0,0,1,1,4,0,0,0,0,0,0,0,2,4,0,0,0,2,capacity,0,0,0};
    p->request=request;
    p->size=sizeof(request);
    p->reply=reply;
    p->length=size;
    unsigned char before[sizeof(*a)];
    memcpy(before,a,sizeof(*a));
    execute(p,expected);
    if (expected!=PACKAGE_OK) {
        assert(!memcmp(before,a,sizeof(*a)));
    } else {
        assert(a->last==4 && !a->indicator[0] && a->length[0]==4);
        for (unsigned i=0;i<3;i++) assert(!a->rcode[i]);
    }
}

static void check_text(const App *a,const uint8_t *text,unsigned length,unsigned terminator) {
    assert(a->id==3 && !a->indicator[1] && a->length[1]==4);
    assert(!a->indicator[2] && a->length[2]==length);
    if (length) assert(!memcmp(a->text,text,length));
    for (unsigned i=length;i<sizeof(a->text);i++)
        assert(a->text[i]==(i<length+terminator ? 0 : 0x55));
}

static void success(bool wide) {
    Peer p;
    App a;
    unsigned unit=wide ? 2 : 1;
    setup(&p,&a,wide);
    bind_text(&p,&a,BLOCK_SQLT_STR,12*unit);
    p.status=PACKAGE_REJECTED;
    p.code="OUT_CAPACITY";
    run(&p,&a,11,NULL,0,PACKAGE_REJECTED);
    assert(!strcmp(p.session.error,"OUT_CAPACITY"));

    p.status=PACKAGE_OK;
    bind_text(&p,&a,BLOCK_SQLT_STR,13*unit);
    run(&p,&a,12,found,sizeof(found),PACKAGE_OK);
    check_text(&a,wide ? wide_text : narrow,6*unit,unit);

    // NULL changes metadata only, including after a successful non-NULL E.
    uint8_t previous[sizeof(a.text)];
    memcpy(previous,a.text,sizeof(previous));
    run(&p,&a,12,missing,sizeof(missing),PACKAGE_OK);
    assert(a.id==3 && !memcmp(a.text,previous,sizeof(previous)));
    for (unsigned i=1;i<3;i++) assert(a.indicator[i]==-1 && !a.length[i]);

    reset(&a);
    bind_text(&p,&a,BLOCK_SQLT_STR,unit);
    run(&p,&a,0,empty,sizeof(empty),PACKAGE_OK);
    check_text(&a,NULL,0,unit);

    reset(&a);
    bind_text(&p,&a,BLOCK_SQLT_CHR,12*unit);
    run(&p,&a,12,found,sizeof(found),PACKAGE_OK);
    check_text(&a,wide ? wide_text : narrow,6*unit,0);
    reset(&a);
    run(&p,&a,12,empty,sizeof(empty),PACKAGE_OK);
    check_text(&a,NULL,0,0);
    if (wide) {
        reset(&a);
        run(&p,&a,12,emoji,sizeof(emoji),PACKAGE_OK);
        check_text(&a,(const uint8_t[]){0x3d,0xd8,0,0xde},4,0);
    }
    close_channel(&p);
}

static void failures(void) {
    Peer p;
    App a;
    setup(&p,&a,false);
    run(&p,&a,12,found,sizeof(found),PACKAGE_OK);
    reset(&a);
    a.length[0]=3;
    run(&p,&a,12,NULL,0,PACKAGE_INPUT);
    a.length[0]=4;
    run(&p,&a,12,emoji,sizeof(emoji),PACKAGE_OUTPUT);
    const uint8_t tag[]={RESULT,THREE,2,5,0,0,0,'A',0xf3,0xa0,0x80,0x81};
    run(&p,&a,12,tag,sizeof(tag),PACKAGE_OUTPUT);
    assert(!p.closes && block_bind_buffer(&p.bindings,3));
    run(&p,&a,12,found,sizeof(found),PACKAGE_OK);
    check_text(&a,narrow,6,1);

    reset(&a);
    p.code="STALE_PACKAGE";
    p.status=PACKAGE_REJECTED;
    run(&p,&a,12,NULL,0,PACKAGE_REJECTED);
    assert(!block_bind_buffer(&p.bindings,1));
    run(&p,&a,12,NULL,0,PACKAGE_INPUT);
    close_channel(&p);
}

static void lost_channel(bool eof) {
    Peer p;
    App a;
    setup(&p,&a,false);
    run(&p,&a,12,found,sizeof(found),PACKAGE_OK);
    reset(&a);
    if (eof) p.status=PACKAGE_TRANSPORT;
    run(&p,&a,12,found,sizeof(found)-1,eof ? PACKAGE_TRANSPORT : PACKAGE_PROTOCOL);
    assert(p.closes==1 && !block_bind_buffer(&p.bindings,2));
    run(&p,&a,12,NULL,0,PACKAGE_INPUT);
}

static void in_out(void) {
    const uint8_t desc[]={ID,5,0,0,0,0,2,0,0,0,1,'A',1,'B',BLOCK_IN_OUT,TEXT,BLOCK_OUT,TEXT};
    const uint8_t first[]={ID,2,0,0,0,3,0,2,0,0,0,2,2,0,0,0};
    const uint8_t second[]={ID,2,0,0,0,3,2,2,0,0,0,0xd1,0x91,2,0,0,0,2,2,0,0,0};
    const uint8_t reply[]={RESULT,2,2,0,0,0,0xd1,0x91,2,2,0,0,0,'o','k'};
    Peer p;
    prepare(&p,desc,sizeof(desc),false);
    int16_t ind[]={-1,15};
    uint16_t length[]={99,99};
    uint8_t data[2][3]={{0}};
    for (unsigned i=0;i<2;i++)
        bind_at(&p,i+1,(BlockBuffer){data[i],ind+i,length+i,NULL,BLOCK_SQLT_STR,3});
    p.request=first;
    p.size=sizeof(first);
    p.reply=reply;
    p.length=sizeof(reply);
    execute(&p,PACKAGE_OK);
    assert(!ind[0] && !ind[1] && length[0]==1 && length[1]==2);
    assert(data[0][0]==0xb8 && !data[0][1] && !memcmp(data[1],"ok",3));
    p.request=second;
    p.size=sizeof(second);
    p.reply=missing;
    p.length=sizeof(missing);
    execute(&p,PACKAGE_OK);
    assert(ind[0]==-1 && ind[1]==-1 && !length[0] && !length[1]);
    assert(data[0][0]==0xb8 && !data[0][1] && !memcmp(data[1],"ok",3));
    close_channel(&p);
}

typedef struct {
    _Alignas(int64_t) uint8_t number[3][10]; // unaligned values with guard bytes
    uint8_t text[10];
    int16_t indicator[4];
    uint16_t length[4],rcode[4];
} Mixed;

static void unchanged(Peer *p,const Mixed *app,PackageStatus status) {
    Mixed before;
    memcpy(&before,app,sizeof(before));
    execute(p,status);
    assert(!memcmp(app,&before,sizeof(before)));
}

static void mixed_numbers(bool wide) {
    const uint8_t desc[]={ID,5,0,0,0,0,4,0,0,0,1,'A',1,'B',1,'C',1,'D',
                          BLOCK_IN_OUT,NUMBER,BLOCK_OUT,NUMBER,BLOCK_OUT,NUMBER,BLOCK_OUT,TEXT};
    const uint8_t initial[]={ID,4,0,0,0,3,0,8,0,0,0,2,4,0,0,0,2,8,0,0,0,2,4,0,0,0};
    uint8_t next[]={ID,4,0,0,0,3,1,255,255,255,255,255,255,255,127,8,0,0,0,
                    2,4,0,0,0,2,8,0,0,0,2,4,0,0,0};
    uint8_t reply[]={3,4,0,0,0,1,255,255,255,255,255,255,255,127,
                     1,0,0,0,128,255,255,255,255,1,0,0,0,0,0,0,0,128,
                     2,4,0,0,0,0xf0,0x9f,0x98,0x80};
    Peer p;
    prepare(&p,desc,sizeof(desc),wide);
    Mixed app,expected;
    memset(&app,0x55,sizeof(app));
    app.indicator[0]=-1; // input NULL, including a deliberately stale length
    BlockBuffer number[3];
    for (unsigned i=0;i<3;i++) {
        number[i]=(BlockBuffer){app.number[i]+1,NULL,app.length+i,app.rcode+i,
                               BLOCK_SQLT_INT,i==1 ? 4u : 8u};
        BlockDescriptor id=0;
        assert(block_bind_by_pos(&p.bindings,i+1,&id,number[i])==PACKAGE_INPUT && !id);
        number[i].indicator=app.indicator+i;
        bind_at(&p,i+1,number[i]);
    }
    unsigned unit=wide ? 2 : 1;
    bind_at(&p,4,(BlockBuffer){app.text,app.indicator+3,app.length+3,app.rcode+3,
                              BLOCK_SQLT_STR,5*unit});
    p.request=initial;
    p.size=sizeof(initial);
    p.reply=reply;
    p.length=sizeof(reply);
    // Only the upper four bytes of the 8-byte IN OUT or OUT overlap.
    for (unsigned i=0;i<3;i+=2) {
        BlockBuffer alias=number[1];
        alias.data=app.number[i]+5;
        bind_at(&p,2,alias);
        unchanged(&p,&app,PACKAGE_INPUT);
    }
    bind_at(&p,2,number[1]);
    p.status=PACKAGE_REJECTED;
    p.code="OUT_CAPACITY";
    unchanged(&p,&app,PACKAGE_REJECTED);
    assert(!p.closes && !strcmp(p.session.error,"OUT_CAPACITY"));
    p.status=PACKAGE_OK;
    // Only the last output fails conversion to CP1251.
    if (!wide) unchanged(&p,&app,PACKAGE_OUTPUT);

    reply[33]=1;
    reply[37]='x';
    p.length=sizeof(reply)-3;
    memcpy(&expected,&app,sizeof(expected));
    memset(expected.indicator,0,sizeof(expected.indicator));
    memset(expected.rcode,0,sizeof(expected.rcode));
    expected.length[0]=expected.length[2]=8;
    expected.length[1]=4;
    expected.length[3]=(uint16_t)unit;
    int64_t high=INT64_MAX,low=INT64_MIN,zero=0;
    int32_t small=INT32_MIN;
    memcpy(expected.number[0]+1,&high,8);
    memcpy(expected.number[1]+1,&small,4);
    memcpy(expected.number[2]+1,&low,8);
    memset(expected.text,0,2*unit);
    expected.text[0]='x';
    execute(&p,PACKAGE_OK);
    assert(!memcmp(&app,&expected,sizeof(app)));

    // The previous IN OUT is now the input. Reverse its sign and check
    // that numeric zero has the full registered length at both widths.
    p.request=next;
    p.size=sizeof(next);
    memset(reply+6,0,8);
    reply[13]=128;
    memset(reply+15,0,8);
    memset(reply+24,0,8);
    memcpy(expected.number[0]+1,&low,8);
    small=0;
    memcpy(expected.number[1]+1,&small,4);
    memcpy(expected.number[2]+1,&zero,8);
    execute(&p,PACKAGE_OK);
    assert(!memcmp(&app,&expected,sizeof(app)));

    memset(next+14,0,8);
    next[21]=128;
    const uint8_t nulls[]={3,4,0,0,0,0,0,0,0};
    p.reply=nulls;
    p.length=sizeof(nulls);
    for (unsigned i=0;i<4;i++) {
        expected.indicator[i]=-1;
        expected.length[i]=0;
    }
    execute(&p,PACKAGE_OK);
    assert(!memcmp(&app,&expected,sizeof(app)));

    // A successful frame claiming INT32_MAX+1 in B is malformed. Even
    // the preceding valid 64-bit result must remain unpublished.
    p.request=initial;
    p.size=sizeof(initial);
    p.reply=reply;
    p.length=sizeof(reply)-3;
    reply[6]=1;
    reply[18]=128;
    memset(app.rcode,0x55,sizeof(app.rcode));
    unchanged(&p,&app,PACKAGE_PROTOCOL);
    assert(p.closes==1);
    unchanged(&p,&app,PACKAGE_INPUT);
}

static void limits(bool wide) {
    const uint8_t desc[]={ID,5,0,0,0,0,2,0,0,0,1,'A',1,'B',BLOCK_OUT,NUMBER,BLOCK_OUT,TEXT};
    uint8_t request[]={ID,2,0,0,0,2,4,0,0,0,2,255,127,0,0};
    uint8_t reply[19+BLOCK_MAX_TEXT]={RESULT,1,0,0,0,128,255,255,255,255,2,255,127,0,0};
    uint8_t text[UINT16_MAX];
    int16_t ind[]={1,1};
    uint16_t length[]={0,0};
    int32_t value=0;
    unsigned unit=wide ? 2 : 1;
    Peer p;
    prepare(&p,desc,sizeof(desc),wide);
    bind_at(&p,1,(BlockBuffer){&value,ind,length,NULL,BLOCK_SQLT_INT,4});
    bind_at(&p,2,(BlockBuffer){text,ind+1,length+1,NULL,BLOCK_SQLT_CHR,unit*BLOCK_MAX_TEXT});
    memset(text,0x55,sizeof(text));
    memset(reply+19,'x',BLOCK_MAX_TEXT);
    p.request=request;
    p.size=sizeof(request);
    p.reply=reply;
    p.length=sizeof(reply);
    execute(&p,PACKAGE_OK);
    assert(!ind[0] && !ind[1] && value==INT32_MIN && length[0]==4);
    assert(length[1]==unit*BLOCK_MAX_TEXT && text[length[1]]==0x55);
    for (unsigned i=0;i<length[1];i++) assert(text[i]==(i%unit ? 0 : 'x'));

    memset(reply+6,0,8);
    memset(reply+6,255,3);
    reply[9]=127;
    execute(&p,PACKAGE_OK);
    assert(value==INT32_MAX);
    // The wire rejects a result that requires more than four signed bytes.
    memset(reply+6,0,3);
    reply[9]=128;
    value=0;
    text[0]=0x55;
    execute(&p,PACKAGE_PROTOCOL);
    assert(!value && text[0]==0x55 && p.closes==1);
}

int main(void) {
    mixed_numbers(false);
    mixed_numbers(true);
    limits(false);
    limits(true);
    success(false);
    success(true);
    failures();
    lost_channel(false);
    lost_channel(true);
    in_out();
    puts("PASS atomic block output conversion and publication");
    return 0;
}
