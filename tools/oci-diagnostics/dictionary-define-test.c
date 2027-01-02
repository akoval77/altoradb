#include "dictionary-define.h"
#include "block-bind.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    const char *sql;
    DictionaryDescription projection;
    uint8_t prepared[59];
    uint32_t length;
} Query;

static const Query source={
    "select line,text from user_source",
    {2,{{"LINE",DICTIONARY_NUMBER,DICTIONARY_REQUIRED,19,0,8},
        {"TEXT",DICTIONARY_TEXT,DICTIONARY_REQUIRED,0,0,4000}}},
    {1,0,0,0,0,0,0,0, 1,2,0,0,0,
     4,'L','I','N','E',4,'T','E','X','T', 0,0,0,0,
     1,1,19,0,8,0,0,0, 2,1,0,0,0xa0,0x0f,0,0},43
};
static const Query errors={
    "select text from user_errors",
    {1,{{"TEXT",DICTIONARY_TEXT,DICTIONARY_REQUIRED,0,0,64}}},
    {1,0,0,0,0,0,0,0, 1,1,0,0,0,
     4,'T','E','X','T', 0,0,0,0, 2,1,0,0,64,0,0,0},30
};
static const Query arguments={
    "select data_length from user_arguments",
    {1,{{"DATA_LENGTH",DICTIONARY_NUMBER,DICTIONARY_NULLABLE,19,0,8}}},
    {1,0,0,0,0,0,0,0, 1,1,0,0,0,
     11,'D','A','T','A','_','L','E','N','G','T','H', 0,0,0,0,
     1,2,19,0,8,0,0,0},37
};

static const Query argument_lengths={
    "select argument_name,data_length from user_arguments",
    {2,{{"ARGUMENT_NAME",DICTIONARY_TEXT,DICTIONARY_REQUIRED,0,0,30},
        {"DATA_LENGTH",DICTIONARY_NUMBER,DICTIONARY_NULLABLE,19,0,8}}},
    {1,0,0,0,0,0,0,0, 1,2,0,0,0,
     13,'A','R','G','U','M','E','N','T','_','N','A','M','E',
     11,'D','A','T','A','_','L','E','N','G','T','H', 0,0,0,0,
     2,1,0,0,30,0,0,0, 1,2,19,0,8,0,0,0},59
};

typedef struct {
    BlockSession session;
    const uint8_t *rows;
    uint32_t bytes;
    const Query *query;
    const char *expected;
    PackageStatus status;
    bool closed;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    static const uint8_t executed[]={1,2,0,0,0,0,0,0,0};
    Peer *peer=context;
    const Query *q=peer->query;
    assert(!peer->closed && *peer->expected==op);
    ++peer->expected;
    if (peer->status!=PACKAGE_OK) return peer->status;
    if (op=='P') {
        assert(size==strlen(q->sql) && !memcmp(request,q->sql,size));
        assert(capacity>=q->length);
        memcpy(reply,q->prepared,q->length);
        *length=q->length;
    } else if (op=='E') {
        assert(size==12 && !memcmp(request,q->prepared,8));
        assert(capacity>=sizeof(executed));
        memcpy(reply,executed,sizeof(executed));
        *length=sizeof(executed);
    } else if (op=='F') {
        assert(size==12 && !memcmp(request,executed+1,8));
        static const uint8_t two[]={2,0,0,0};
        assert(!memcmp(request+8,two,4) && peer->rows && peer->bytes<=capacity);
        memcpy(reply,peer->rows,peer->bytes);
        *length=peer->bytes;
    } else {
        assert((op=='X' || op=='R') && size==8);
        assert(!memcmp(request,op=='X' ? executed+1 : q->prepared,8));
        *length=0;
    }
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *peer=context;
    assert(!peer->closed);
    peer->closed=true;
    dictionary_disconnect(&peer->session);
    block_disconnect(&peer->session);
}

static PackageWire channel(Peer *peer,const char *expected) {
    static const uint64_t session=17;
    *peer=(Peer){.session={peer,&session,"",NULL,NULL},.expected=expected};
    return (PackageWire){peer,exchange,close_channel,&peer->session};
}

static PackageStatus prepare(DictionaryDefines *defs,const PackageWire *wire,
                             const Query *q,bool wide) {
    Peer *peer=wire->context;
    peer->query=q;
    return dictionary_define_prepare(defs,wire,q->sql,strlen(q->sql),&q->projection,wide);
}

static void check_name(const DictionaryAttributes *a,const char *name,bool wide) {
    unsigned unit=wide ? 2 : 1;
    assert(a && a->name_bytes==strlen(name)*unit);
    for (size_t i=0;i<=strlen(name);i++) {
        assert(a->name[i*unit]==name[i]);
        if (wide) assert(!a->name[i*unit+1]);
    }
}

static void metadata(const Query *query,bool wide) {
    Peer peer;
    PackageWire wire=channel(&peer,"PR");
    DictionaryDefines defs={0};
    assert(!dictionary_param_count(&defs) && !dictionary_param_get(&defs,1));
    assert(prepare(&defs,&wire,query,wide)==PACKAGE_OK);
    assert(prepare(&defs,&wire,query,!wide)==PACKAGE_INPUT);
    uint32_t count=dictionary_param_count(&defs);
    assert(count==query->projection.count);
    assert(!dictionary_param_get(&defs,0) && !dictionary_param_get(&defs,count+1));
    for (uint32_t pos=1;pos<=count;pos++) {
        DictionaryParam *first=dictionary_param_get(&defs,pos);
        DictionaryParam *second=dictionary_param_get(&defs,pos);
        assert(first && second && first!=second);
        const DictionaryAttributes *a=dictionary_param_attributes(&defs,first);
        const DictionaryAttributes *b=dictionary_param_attributes(&defs,second);
        const DictionaryColumn *column=&query->projection.columns[pos-1];
        check_name(a,column->name,wide);
        assert(b && a->name!=b->name && a->name!=(const uint8_t *)defs.plan.description.columns[pos-1].name);
        dictionary_param_free(&first);
        assert(!first && !dictionary_param_attributes(&defs,first));
        assert(dictionary_param_attributes(&defs,second)==b);
        check_name(b,column->name,wide);
        assert(!b->scale && b->is_null==(query==&arguments));
        if (column->tag==DICTIONARY_NUMBER) {
            assert(column->width==8 && b->data_type==2 && b->data_size==22 && b->precision==19);
            assert(!b->char_size && !b->charset_id && !b->charset_form);
        } else {
            unsigned width=query==&source ? 4000 : 64;
            assert(b->data_type==1 && !b->precision && b->char_size==width);
            assert(b->data_size==width*(wide ? 2 : 1));
            assert(b->charset_id==(wide ? 1000 : 171) && b->charset_form==1);
        }
        dictionary_param_free(&second);
    }
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
}

static void lifecycle(bool wide) {
    Peer peer;
    PackageWire wire=channel(&peer,"PEXER");
    DictionaryDefines defs={0};
    assert(dictionary_define_execute(&defs,0,16)==PACKAGE_INPUT);
    assert(prepare(&defs,&wire,&source,wide)==PACKAGE_OK);
    DictionaryParam *param=dictionary_param_get(&defs,2);
    const DictionaryAttributes *a=dictionary_param_attributes(&defs,param);
    assert(a && dictionary_define_execute(&defs,1,16)==PACKAGE_INPUT);
    assert(dictionary_define_execute(&defs,0,17)==PACKAGE_INPUT);
    assert(dictionary_define_execute(&defs,1,0)==PACKAGE_INPUT);
    for (unsigned i=0;i<2;i++) {
        assert(dictionary_define_execute(&defs,0,16)==PACKAGE_OK);
        assert(!defs.executed && !defs.plan.cursor && !defs.total && !defs.fetched);
        assert(dictionary_fetch(&defs.plan,1)==PACKAGE_INPUT);
        assert(dictionary_param_attributes(&defs,param)==a && dictionary_param_count(&defs)==2);
        assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK && defs.executed);
        assert(defs.plan.cursor && !defs.total && !defs.fetched);
        // Simulate a previous successful batch before DESCRIBE_ONLY.
        defs.total=3;
        defs.fetched=1;
    }
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
    assert(!dictionary_param_count(&defs) && !dictionary_param_attributes(&defs,param));
    dictionary_param_free(&param);
}

static void ownership(void) {
    Peer peer,other;
    PackageWire wire=channel(&peer,"PRPR"),second=channel(&other,"P");
    DictionaryDefines defs={0},foreign={0};
    assert(prepare(&defs,&wire,&source,false)==PACKAGE_OK);
    assert(prepare(&foreign,&second,&source,false)==PACKAGE_OK);
    DictionaryParam *param=dictionary_param_get(&defs,1);
    assert(param && !dictionary_param_attributes(&foreign,param));
    DictionaryDefines copy=defs;
    assert(!dictionary_param_count(&copy) && !dictionary_param_get(&copy,1));
    assert(!dictionary_param_attributes(&copy,param));
    assert(dictionary_define_release(&defs)==PACKAGE_OK);
    assert(prepare(&defs,&wire,&source,false)==PACKAGE_OK);
    assert(!dictionary_param_attributes(&defs,param));
    dictionary_param_free(&param);
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);

    param=dictionary_param_get(&foreign,1);
    assert(param && !*other.expected);
    close_channel(&other);
    assert(!dictionary_param_count(&foreign) && !dictionary_param_attributes(&foreign,param));
    dictionary_param_free(&param);
}

static void failures(void) {
    Peer peer;
    PackageWire wire=channel(&peer,"PPEX");
    DictionaryDefines defs={0};
    peer.status=PACKAGE_REJECTED;
    assert(prepare(&defs,&wire,&source,true)==PACKAGE_REJECTED);
    assert(!dictionary_param_count(&defs) && !dictionary_param_get(&defs,1));
    peer.status=PACKAGE_OK;
    assert(prepare(&defs,&wire,&source,true)==PACKAGE_OK);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    peer.status=PACKAGE_TRANSPORT;
    assert(dictionary_define_execute(&defs,0,16)==PACKAGE_TRANSPORT);
    assert(!defs.executed && !dictionary_param_count(&defs) && peer.closed && !*peer.expected);
}

static bool same(DictionaryDefineId a,DictionaryDefineId b) {
    return a.generation==b.generation && a.position==b.position;
}

static void check_array(const DictionaryDefines *defs,uint32_t pos,Buffer b,
                        uint32_t bytes,uint32_t capacity) {
    const DictionaryArray *a=dictionary_define_buffer(defs,pos);
    assert(a && a->capacity==capacity && a->buffer.stride==bytes);
    assert(a->buffer.data==b.data && a->buffer.type==b.type &&
           a->buffer.indicator==b.indicator && a->buffer.length==b.length &&
           a->buffer.rcode==b.rcode);
}

static void registration(bool wide) {
    Peer peer;
    PackageWire wire=channel(&peer,"PEEXRPR");
    DictionaryDefines defs={0};
    int32_t numbers[3]={0};
    double floats[2]={0};
    int16_t indicators[3]={0};
    uint16_t lengths[3]={0},codes[3]={0};
    char data[16]={0};
    Buffer line={numbers,indicators,lengths,codes,SQLT_INT,0};
    Buffer replacement={.data=floats,.type=SQLT_FLT};
    Buffer text={.data=data,.type=SQLT_CHR};
    DictionaryDefineId id={0};
    assert(dictionary_define_by_pos(&defs,1,&id,line,4,3,0)==PACKAGE_INPUT);
    assert(prepare(&defs,&wire,&source,wide)==PACKAGE_OK);
    assert(dictionary_define_by_pos(&defs,0,&id,line,4,3,0)==PACKAGE_INPUT);
    assert(dictionary_define_by_pos(&defs,3,&id,line,4,3,0)==PACKAGE_INPUT);
    assert(dictionary_define_by_pos(&defs,1,NULL,line,4,3,0)==PACKAGE_INPUT);
    assert(dictionary_define_by_pos(&defs,1,&id,(Buffer){.type=SQLT_INT},4,3,0)==PACKAGE_INPUT);
    assert(dictionary_define_by_pos(&defs,1,&id,line,4,0,0)==PACKAGE_INPUT);
    assert(dictionary_define_by_pos(&defs,1,&id,line,4,3,16)==PACKAGE_INPUT);
    assert(!id.generation && !id.position && !dictionary_define_buffer(&defs,1));
    assert(dictionary_define_by_pos(&defs,1,&id,line,4,3,0)==PACKAGE_OK);
    DictionaryDefineId first=id;
    assert(first.generation && first.position==1);
    assert(dictionary_define_by_pos(&defs,2,&id,text,8,2,0)==PACKAGE_OK);
    DictionaryDefineId second=id;
    assert(second.position==2 && !same(first,second));
    check_array(&defs,1,line,4,3);
    check_array(&defs,2,text,8,2);

    // One output variable alternates between both positions across E.
    assert(dictionary_define_by_pos(&defs,1,&id,replacement,8,2,0)==PACKAGE_OK);
    assert(same(first,id) && dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    check_array(&defs,1,replacement,8,2);
    check_array(&defs,2,text,8,2);
    assert(dictionary_define_by_pos(&defs,2,&id,line,4,3,0)==PACKAGE_INPUT);
    assert(same(first,id));
    check_array(&defs,2,text,8,2);
    text.type=SQLT_STR;
    text.length=lengths;
    assert(dictionary_define_by_pos(&defs,2,&id,text,16,1,0)==PACKAGE_OK);
    assert(same(second,id));
    check_array(&defs,1,replacement,8,2);
    check_array(&defs,2,text,16,1);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    check_array(&defs,1,replacement,8,2);
    check_array(&defs,2,text,16,1);
    assert(dictionary_define_execute(&defs,0,16)==PACKAGE_OK);
    check_array(&defs,1,replacement,8,2);
    check_array(&defs,2,text,16,1);
    assert(dictionary_define_release(&defs)==PACKAGE_OK);
    assert(!dictionary_define_buffer(&defs,1) && !dictionary_define_buffer(&defs,2));

    assert(prepare(&defs,&wire,&source,wide)==PACKAGE_OK);
    assert(!dictionary_define_buffer(&defs,1) && !dictionary_define_buffer(&defs,2));
    DictionaryDefineId fresh={0};
    assert(dictionary_define_by_pos(&defs,1,&fresh,line,4,3,0)==PACKAGE_OK);
    assert(!same(first,fresh));
    assert(dictionary_define_by_pos(&defs,1,&id,replacement,8,2,0)==PACKAGE_INPUT);
    assert(same(second,id));
    assert(dictionary_define_by_pos(&defs,1,&first,replacement,8,2,0)==PACKAGE_INPUT);
    check_array(&defs,1,line,4,3);
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
}

static void formats(bool wide) {
    static const struct {uint16_t type; uint32_t bytes;} valid[]={
        {SQLT_NUM,21},{SQLT_NUM,22},{SQLT_VNU,22},{SQLT_FLT,4},{SQLT_FLT,8},
        {SQLT_INT,1},{SQLT_INT,2},{SQLT_INT,4},{SQLT_INT,8},
        {SQLT_UIN,1},{SQLT_UIN,2},{SQLT_UIN,4},{SQLT_UIN,8}
    },invalid[]={
        {SQLT_DAT,7},{0,1},{SQLT_NUM,20},{SQLT_NUM,23},{SQLT_VNU,21},
        {SQLT_INT,3},{SQLT_INT,65540},{SQLT_UIN,5},{SQLT_FLT,2},
        {SQLT_STR,1},{SQLT_CHR,0},{SQLT_CHR,65536},{SQLT_CHR,65538},{SQLT_STR,UINT32_MAX}
    };
    Peer peer;
    PackageWire wire=channel(&peer,"PR");
    DictionaryDefines defs={0};
    assert(prepare(&defs,&wire,&source,wide)==PACKAGE_OK);
    DictionaryDefineId id={0};
    static unsigned char data[UINT16_MAX];
    Buffer b={.data=data};
    for (unsigned i=0;i<sizeof(valid)/sizeof(*valid);i++) {
        b.type=valid[i].type;
        uint32_t size=valid[i].bytes;
        assert(dictionary_define_by_pos(&defs,1,&id,b,size,1,0)==PACKAGE_OK);
        check_array(&defs,1,b,size,1);
        assert(dictionary_define_by_pos(&defs,2,&id,b,size,1,0)==PACKAGE_INPUT);
        assert(!dictionary_define_buffer(&defs,2));
    }
    for (uint32_t pos=1;pos<=2;pos++) {
        b.type=SQLT_CHR;
        assert(dictionary_define_by_pos(&defs,pos,&id,b,wide ? 2 : 1,1,0)==PACKAGE_OK);
        assert(dictionary_define_by_pos(&defs,pos,&id,b,UINT16_MAX-wide,1,0)==PACKAGE_OK);
        check_array(&defs,pos,b,UINT16_MAX-wide,1);
        if (wide) assert(dictionary_define_by_pos(&defs,pos,&id,b,3,1,0)==PACKAGE_INPUT);
        b.type=SQLT_STR;
        if (wide) {
            assert(dictionary_define_by_pos(&defs,pos,&id,b,2,1,0)==PACKAGE_INPUT);
            assert(dictionary_define_by_pos(&defs,pos,&id,b,5,1,0)==PACKAGE_INPUT);
        }
        uint32_t min=wide ? 4 : 2;
        assert(dictionary_define_by_pos(&defs,pos,&id,b,min,1,0)==PACKAGE_OK);
        DictionaryDefineId saved=id;
        for (unsigned i=0;i<sizeof(invalid)/sizeof(*invalid);i++) {
            Buffer bad={.data=data,.type=invalid[i].type};
            assert(dictionary_define_by_pos(&defs,pos,&id,bad,invalid[i].bytes,1,0)==PACKAGE_INPUT);
            assert(same(saved,id));
            check_array(&defs,pos,b,min,1);
        }
    }
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
}

static void foreign_ids(void) {
    static const Query message={
        .sql="begin dbms_output.put_line(:msg); end;",
        .prepared={3,0,0,0,0,0,0,0, 5,0,0,0,0, 1,0,0,0,
                   3,'M','S','G', BLOCK_IN,0xff,0x7f,0,0},
        .length=26
    };
    Peer peer,other;
    PackageWire wire=channel(&peer,"PPP"),second=channel(&other,"PR");
    DictionaryDefines a={0},b={0},c={0};
    Query another=source;
    another.prepared[0]=2;
    assert(prepare(&a,&wire,&source,false)==PACKAGE_OK);
    assert(prepare(&b,&wire,&another,false)==PACKAGE_OK);
    assert(prepare(&c,&second,&source,false)==PACKAGE_OK);
    assert(a.plan.id==c.plan.id && a.plan.session==c.plan.session);
    int32_t number=0,replacement=0;
    Buffer in={.data=&number,.type=SQLT_INT},out={.data=&replacement,.type=SQLT_INT};
    DictionaryDefineId first={0},other_plan={0},other_channel={0};
    assert(dictionary_define_by_pos(&a,1,&first,in,4,1,0)==PACKAGE_OK);
    assert(dictionary_define_by_pos(&b,1,&other_plan,in,4,1,0)==PACKAGE_OK);
    assert(dictionary_define_by_pos(&c,1,&other_channel,in,4,1,0)==PACKAGE_OK);

    peer.query=&message;
    BlockBindings bindings={0};
    BlockDescriptor bind=0;
    BlockBuffer msg={.data=&number,.type=BLOCK_SQLT_STR,.bytes=4};
    assert(block_bind_prepare(&bindings,&wire,17,message.sql,strlen(message.sql),false)==PACKAGE_OK);
    assert(block_bind_by_pos(&bindings,1,&bind,msg)==PACKAGE_OK && bind);
    DictionaryParam *param=dictionary_param_get(&a,1);
    assert(param);
    DictionaryDefineId foreign[]={other_plan,other_channel,{.generation=bind},
        {.generation=(uintptr_t)param},{first.generation,2},{first.generation,UINT32_MAX}};
    for (unsigned i=0;i<sizeof(foreign)/sizeof(*foreign);i++) {
        DictionaryDefineId id=foreign[i];
        assert(dictionary_define_by_pos(&a,1,&id,out,4,1,0)==PACKAGE_INPUT);
        assert(same(id,foreign[i]));
        check_array(&a,1,in,4,1);
    }
    dictionary_param_free(&param);
    assert(dictionary_define_release(&c)==PACKAGE_OK && !*other.expected);
    assert(!*peer.expected);
    close_channel(&peer);
    assert(!dictionary_define_buffer(&a,1) && !dictionary_define_buffer(&b,1));
    assert(!block_bind_buffer(&bindings,1));
    assert(dictionary_define_by_pos(&a,1,&first,out,4,1,0)==PACKAGE_INPUT);

    wire=channel(&peer,"PR");
    assert(prepare(&a,&wire,&source,false)==PACKAGE_OK);
    assert(!dictionary_define_buffer(&a,1));
    assert(dictionary_define_by_pos(&a,1,&first,out,4,1,0)==PACKAGE_INPUT);
    assert(dictionary_define_release(&a)==PACKAGE_OK && !*peer.expected);
}

typedef struct {
    uint8_t data[3*24];
    int16_t indicator[3];
    uint16_t length[3],rcode[3];
} Output;

static Buffer output(Output *a,uint16_t type) {
    return (Buffer){a->data,a->indicator,a->length,a->rcode,type,0};
}

static void define(DictionaryDefines *defs,unsigned pos,Buffer b,unsigned bytes,unsigned rows) {
    DictionaryDefineId id={0};
    assert(dictionary_define_by_pos(defs,pos,&id,b,bytes,rows,0)==PACKAGE_OK);
}

static void fetch(Peer *peer,DictionaryDefines *defs,const uint8_t *rows,uint32_t bytes) {
    peer->rows=rows;
    peer->bytes=bytes;
    assert(dictionary_fetch(&defs->plan,2)==PACKAGE_OK);
}

static void numbers(bool wide) {
    static const uint8_t rows[]={2,0,0,0,
        2,1,0,0,0,'A', 1,0x80,255,255,255,255,255,255,255,
        2,1,0,0,0,'B', 1,0x7f,0,0,0,0,0,0,0};
    static const uint8_t nullable[]={2,0,0,0,
        2,1,0,0,0,'A', 1,16,0,0,0,0,0,0,0, 2,1,0,0,0,'B', 0};
    Peer peer;
    PackageWire wire=channel(&peer,"PEFFR");
    DictionaryDefines defs={0};
    assert(prepare(&defs,&wire,&argument_lengths,wide)==PACKAGE_OK);
    Output name,n;
    memset(&name,0x55,sizeof(name));
    memset(&n,0x55,sizeof(n));
    define(&defs,1,output(&name,SQLT_CHR),4,3);
    define(&defs,2,output(&n,SQLT_INT),1,3);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    assert(dictionary_define_deliver(&defs)==PACKAGE_INPUT);
    fetch(&peer,&defs,rows,sizeof(rows));
    define(&defs,2,output(&n,SQLT_INT),1,1);
    assert(dictionary_define_deliver(&defs)==PACKAGE_INPUT);
    Buffer alias=output(&n,SQLT_INT);
    alias.rcode=name.length+1;
    define(&defs,2,alias,1,3);
    assert(dictionary_define_deliver(&defs)==PACKAGE_INPUT);
    assert(name.data[0]==0x55 && name.length[1]==0x5555 && n.data[0]==0x55);
    define(&defs,2,output(&n,SQLT_INT),1,3);
    assert(dictionary_define_deliver(&defs)==PACKAGE_OK);
    assert(n.data[0]==0x80 && n.data[1]==0x7f && n.data[2]==0x55);
    assert(name.data[0]=='A' && name.data[4]=='B');
    for (unsigned i=0;i<2;i++) {
        assert(!n.indicator[i] && n.length[i]==1 && !n.rcode[i]);
        assert(!name.indicator[i] && name.length[i]==(wide ? 2 : 1) && !name.rcode[i]);
    }
    assert(n.indicator[2]==0x5555 && n.length[2]==0x5555 && n.rcode[2]==0x5555);
    fetch(&peer,&defs,nullable,sizeof(nullable));
    for (unsigned prefix=0;prefix<=1;prefix++) {
        memset(&n,0x55,sizeof(n));
        define(&defs,2,output(&n,prefix ? SQLT_VNU : SQLT_NUM),22,3);
        assert(dictionary_define_deliver(&defs)==PACKAGE_OK);
        if (prefix) assert(n.data[0]==2);
        assert(n.data[prefix]==0xc1 && n.data[prefix+1]==0x11);
        assert(!n.indicator[0] && n.length[0]==2+prefix && !n.rcode[0]);
        assert(n.indicator[1]==-1 && !n.length[1] && !n.rcode[1]);
        for (unsigned i=2+prefix;i<44;i++) assert(n.data[i]==0x55);
    }
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
    assert(dictionary_define_deliver(&defs)==PACKAGE_INPUT);
}

static void strings(bool wide) {
    static const uint8_t rows[]={2,0,0,0,
        1,1,0,0,0,0,0,0,0, 2,4,0,0,0,0xd1,0x91,0xd0,0xb6,
        1,2,0,0,0,0,0,0,0, 2,0,0,0,0};
    static const uint8_t narrow[]={0xb8,0xe6},utf16[]={0x51,4,0x36,4};
    unsigned unit=wide ? 2 : 1;
    Peer peer;
    PackageWire wire=channel(&peer,"PEFFR");
    DictionaryDefines defs={0};
    assert(prepare(&defs,&wire,&source,wide)==PACKAGE_OK);
    Output n,t;
    memset(&n,0x55,sizeof(n));
    memset(&t,0x55,sizeof(t));
    define(&defs,1,output(&n,SQLT_INT),4,3);
    define(&defs,2,output(&t,SQLT_STR),4*unit,3);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    fetch(&peer,&defs,rows,sizeof(rows));
    assert(dictionary_define_deliver(&defs)==PACKAGE_OK);
    assert(!memcmp(t.data,wide ? utf16 : narrow,2*unit));
    assert(!t.indicator[0] && t.length[0]==2*unit && !t.rcode[0]);
    assert(!t.indicator[1] && !t.length[1] && !t.rcode[1]);
    for (unsigned i=2*unit;i<8*unit;i++) {
        bool zero=i<3*unit || (i>=4*unit && i<5*unit);
        assert(t.data[i]==(zero ? 0 : 0x55));
    }

    Buffer text=output(&t,SQLT_CHR);
    text.length=NULL;
    define(&defs,2,text,4*unit,3);
    assert(dictionary_define_deliver(&defs)==PACKAGE_OK);
    assert(!memcmp(t.data,wide ? utf16 : narrow,2*unit));
    for (unsigned i=2*unit;i<8*unit;i++)
        assert(t.data[i]==(wide && i%2 ? 0 : ' '));

    uint8_t full[4+9+5+4000]={1,0,0,0, 1,1,0,0,0,0,0,0,0, 2,0xa0,0x0f,0,0};
    memset(full+18,'a',4000);
    fetch(&peer,&defs,full,sizeof(full));
    uint8_t data[8004];
    memset(data,0x55,sizeof(data));
    text=(Buffer){.type=SQLT_STR,.data=data,.length=t.length};
    define(&defs,2,text,4000*unit,1);
    assert(dictionary_define_deliver(&defs)==PACKAGE_OUTPUT);
    assert(t.length[0]==2*unit);
    for (unsigned i=0;i<sizeof(data);i++) assert(data[i]==0x55);
    define(&defs,2,text,4001*unit,1);
    assert(dictionary_define_deliver(&defs)==PACKAGE_OK && t.length[0]==4000*unit);
    for (unsigned i=0;i<4000*unit;i++) assert(data[i]==(wide && i%2 ? 0 : 'a'));
    for (unsigned i=4000*unit;i<sizeof(data);i++) assert(data[i]==(i<4001*unit ? 0 : 0x55));
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
}

static void last_cell(bool wide) {
    static const uint8_t overflow[]={2,0,0,0,
        2,1,0,0,0,'A', 1,1,0,0,0,0,0,0,0,
        2,1,0,0,0,'B', 1,128,0,0,0,0,0,0,0};
    static const uint8_t missing[]={2,0,0,0,
        2,1,0,0,0,'A', 1,1,0,0,0,0,0,0,0,
        2,1,0,0,0,'B', 0};
    static const uint8_t short_text[]={2,0,0,0,
        1,1,0,0,0,0,0,0,0, 2,1,0,0,0,'A',
        1,2,0,0,0,0,0,0,0, 2,2,0,0,0,'B','C'};
    static const uint8_t tag[]={2,0,0,0,
        1,1,0,0,0,0,0,0,0, 2,1,0,0,0,'A',
        1,2,0,0,0,0,0,0,0, 2,5,0,0,0,'B',0xf3,0xa0,0x80,0x81};
    static const uint8_t emoji[]={2,0,0,0,
        1,1,0,0,0,0,0,0,0, 2,1,0,0,0,'A',
        1,2,0,0,0,0,0,0,0, 2,4,0,0,0,0xf0,0x9f,0x98,0x80};
    Peer peer;
    PackageWire wire=channel(&peer,wide ? "PEFFRPEFFR" : "PEFFRPEFFFR");
    DictionaryDefines defs={0};
    Output app[2],before[2];
    memset(app,0x55,sizeof(app));
    memcpy(before,app,sizeof(before));
    assert(prepare(&defs,&wire,&argument_lengths,wide)==PACKAGE_OK);
    Buffer text=output(&app[0],SQLT_CHR),number=output(&app[1],SQLT_INT);
    define(&defs,1,text,4,2);
    define(&defs,2,number,1,2);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    fetch(&peer,&defs,overflow,sizeof(overflow));
    assert(dictionary_define_deliver(&defs)==PACKAGE_OUTPUT && !memcmp(app,before,sizeof(app)));
    number.indicator=NULL;
    define(&defs,2,number,1,2);
    fetch(&peer,&defs,missing,sizeof(missing));
    assert(dictionary_define_deliver(&defs)==PACKAGE_OUTPUT && !memcmp(app,before,sizeof(app)));
    assert(dictionary_define_release(&defs)==PACKAGE_OK);

    assert(prepare(&defs,&wire,&source,wide)==PACKAGE_OK);
    define(&defs,1,output(&app[0],SQLT_INT),4,2);
    text=output(&app[1],SQLT_STR);
    define(&defs,2,text,wide ? 4 : 2,2);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    fetch(&peer,&defs,short_text,sizeof(short_text));
    assert(dictionary_define_deliver(&defs)==PACKAGE_OUTPUT && !memcmp(app,before,sizeof(app)));
    define(&defs,2,text,8,2);
    if (!wide) {
        fetch(&peer,&defs,tag,sizeof(tag));
        assert(dictionary_define_deliver(&defs)==PACKAGE_OUTPUT && !memcmp(app,before,sizeof(app)));
    }
    fetch(&peer,&defs,emoji,sizeof(emoji));
    if (!wide) {
        assert(dictionary_define_deliver(&defs)==PACKAGE_OUTPUT && !memcmp(app,before,sizeof(app)));
    } else {
        static const uint8_t pair[]={0x3d,0xd8,0,0xde,0,0};
        assert(dictionary_define_deliver(&defs)==PACKAGE_OK && app[1].length[1]==4);
        assert(!memcmp(app[1].data+8,pair,sizeof(pair)));
    }
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
}

static void check_fetch(DictionaryDefines *defs,int rc,PackageStatus status,
                        unsigned fetched,unsigned total) {
    DictionaryFetch result=dictionary_define_fetch(defs,2,DICTIONARY_FETCH_NEXT,0,0);
    assert(result.rc==rc && result.status==status);
    assert(defs->fetched==fetched && defs->total==total);
}

static void bad_arrays(DictionaryDefines *defs,Output *app) {
    check_fetch(defs,-1,PACKAGE_INPUT,0,0);
    define(defs,1,output(&app[0],SQLT_STR),18,2);
    check_fetch(defs,-1,PACKAGE_INPUT,0,0);
    Buffer number=output(&app[1],SQLT_INT);
    define(defs,2,number,4,1);
    check_fetch(defs,-1,PACKAGE_INPUT,0,0);
    for (unsigned i=0;i<7;i++) {
        Buffer b=number;
        switch (i) {
        case 0: b.data=(void *)(UINTPTR_MAX-6); break;
        case 1: b.indicator=(int16_t *)(UINTPTR_MAX-1); break;
        case 2: b.length=(uint16_t *)(UINTPTR_MAX-1); break;
        case 3: b.rcode=(uint16_t *)(UINTPTR_MAX-1); break;
        case 4: b.data=app[0].data+35; break;
        case 5: b.rcode=app[0].length+1; break;
        case 6: b.length=b.rcode; break;
        }
        define(defs,2,b,4,2);
        check_fetch(defs,-1,PACKAGE_INPUT,0,0);
    }
    define(defs,2,number,4,2);
    assert(dictionary_define_fetch(defs,2,1,0,0).status==PACKAGE_INPUT);
    assert(dictionary_define_fetch(defs,2,2,-1,0).status==PACKAGE_INPUT);
    assert(dictionary_define_fetch(defs,2,2,1,0).status==PACKAGE_INPUT);
    assert(dictionary_define_fetch(defs,2,2,0,1).status==PACKAGE_INPUT);
    assert(dictionary_define_fetch(defs,UINT32_MAX,2,0,0).status==PACKAGE_INPUT);
}

static void sequential(bool wide) {
    static const uint8_t first[]={2,0,0,0,
        2,6,0,0,0,'P','_','L','A','S','T',0,
        2,4,0,0,0,'P','_','I','D',0};
    static const uint8_t last[]={1,0,0,0,
        2,8,0,0,0,'P','_','S','T','A','T','U','S',1,16,0,0,0,0,0,0,0};
    static const uint8_t empty[]={0,0,0,0};
    unsigned unit=wide ? 2 : 1;
    Peer peer;
    PackageWire wire=channel(&peer,"PEFFXEFFEFFEFFR");
    DictionaryDefines defs={0};
    Output app[2],saved[2];
    memset(app,0x55,sizeof(app));
    assert(prepare(&defs,&wire,&argument_lengths,wide)==PACKAGE_OK);
    check_fetch(&defs,-1,PACKAGE_INPUT,0,0);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    bad_arrays(&defs,app);
    peer.rows=first;
    peer.bytes=sizeof(first);
    check_fetch(&defs,0,PACKAGE_OK,2,2);
    assert(app[0].length[0]==6*unit && app[0].length[1]==4*unit);
    assert(app[1].indicator[0]==-1 && app[1].indicator[1]==-1);
    memcpy(saved,app,sizeof(app));
    peer.rows=last;
    peer.bytes=sizeof(last);
    check_fetch(&defs,100,PACKAGE_OK,1,3);
    assert(app[0].length[0]==8*unit && !app[1].indicator[0] && app[1].data[0]==16);
    for (unsigned i=0;i<2;i++) {
        unsigned stride=i ? 4 : 18;
        assert(!memcmp(app[i].data+stride,saved[i].data+stride,sizeof(app[i].data)-stride));
        assert(app[i].indicator[1]==saved[i].indicator[1] && app[i].length[1]==saved[i].length[1]);
        assert(app[i].rcode[1]==saved[i].rcode[1]);
    }
    memcpy(saved,app,sizeof(app));
    check_fetch(&defs,100,PACKAGE_OK,0,3);
    assert(!memcmp(app,saved,sizeof(app)));
    assert(dictionary_define_execute(&defs,0,DICTIONARY_DESCRIBE_ONLY)==PACKAGE_OK);
    check_fetch(&defs,-1,PACKAGE_INPUT,0,0);

    // Exact multiple: only an additional empty F discovers EOF.
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    peer.rows=first;
    peer.bytes=sizeof(first);
    check_fetch(&defs,0,PACKAGE_OK,2,2);
    memcpy(saved,app,sizeof(app));
    peer.rows=empty;
    peer.bytes=sizeof(empty);
    check_fetch(&defs,100,PACKAGE_OK,0,2);
    check_fetch(&defs,100,PACKAGE_OK,0,2);
    assert(!memcmp(app,saved,sizeof(app)));

    // A conversion error on the short second batch must not look like EOF.
    define(&defs,1,output(&app[0],SQLT_STR),7*unit,2);
    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK);
    peer.rows=first;
    peer.bytes=sizeof(first);
    check_fetch(&defs,0,PACKAGE_OK,2,2);
    memcpy(saved,app,sizeof(app));
    peer.rows=last;
    peer.bytes=sizeof(last);
    check_fetch(&defs,-1,PACKAGE_OUTPUT,0,2);
    assert(!memcmp(app,saved,sizeof(app)));
    check_fetch(&defs,-1,PACKAGE_INPUT,0,2);
    define(&defs,1,output(&app[0],SQLT_STR),9*unit,2);
    check_fetch(&defs,-1,PACKAGE_INPUT,0,2);
    assert(dictionary_define_deliver(&defs)==PACKAGE_INPUT && !memcmp(app,saved,sizeof(app)));

    assert(dictionary_define_execute(&defs,0,0)==PACKAGE_OK && !defs.total && !defs.fetched);
    peer.rows=first;
    peer.bytes=sizeof(first);
    check_fetch(&defs,0,PACKAGE_OK,2,2);
    assert(app[0].length[0]==6*unit && app[0].length[1]==4*unit);
    peer.rows=last;
    peer.bytes=sizeof(last);
    check_fetch(&defs,100,PACKAGE_OK,1,3);
    assert(app[0].length[0]==8*unit && app[1].data[0]==16);
    assert(dictionary_define_release(&defs)==PACKAGE_OK && !*peer.expected);
    check_fetch(&defs,-1,PACKAGE_INPUT,0,0);
}

int main(void) {
    for (int wide=0;wide<=1;wide++) {
        metadata(&source,wide);
        metadata(&errors,wide);
        metadata(&arguments,wide);
        lifecycle(wide);
        registration(wide);
        formats(wide);
        numbers(wide);
        strings(wide);
        last_cell(wide);
        sequential(wide);
    }
    ownership();
    foreign_ids();
    failures();
    puts("dictionary define metadata, registration, output and fetch: ok");
    return 0;
}
