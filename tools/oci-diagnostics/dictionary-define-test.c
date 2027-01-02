#include "dictionary-define.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    const char *sql;
    DictionaryDescription projection;
    uint8_t prepared[43];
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

typedef struct {
    BlockSession session;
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

int main(void) {
    for (int wide=0;wide<=1;wide++) {
        metadata(&source,wide);
        metadata(&errors,wide);
        metadata(&arguments,wide);
        lifecycle(wide);
    }
    ownership();
    failures();
    puts("dictionary define metadata: ok");
    return 0;
}
