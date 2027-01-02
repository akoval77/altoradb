// Synthetic sessions. No SQL, values or session data are printed.
#include "package-loopback.h"
#include "block-bind.h"
#include "dictionary-define.h"
#include <assert.h>
#include <stdlib.h>
#include <string.h>

static const char source[]="select * from user_source";
static const DictionaryDescription columns={6,{
    {"SCHEMA_NAME",2,1,0,0,30}, {"NAME",2,1,0,0,30}, {"TYPE",2,1,0,0,12},
    {"LINE",1,1,19,0,8}, {"PIECE",1,1,19,0,8}, {"TEXT",2,1,0,0,4000}
}};

static PackageStatus prepare(PackageLoopback *c,DictionaryPlan *p) {
    return dictionary_prepare(p,&c->wire,source,sizeof(source)-1,&columns);
}

static void open_cursor(PackageLoopback *c,DictionaryPlan *p) {
    assert(prepare(c,p)==PACKAGE_OK);
    assert(p->row_width==4110 && dictionary_limit(p)==255);
    assert(dictionary_fetch(p,1)==PACKAGE_INPUT);
    assert(dictionary_execute(p)==PACKAGE_OK);
}

static void interleaved(PackageLoopback *a,uint16_t port) {
    PackageLoopback b;
    assert(package_connect(&b,port,5000)==PACKAGE_OK);
    DictionaryPlan x={0},y={0};
    PackageWire wrong=a->wire;
    wrong.context=&b;
    assert(dictionary_prepare(&x,&wrong,source,sizeof(source)-1,&columns)==PACKAGE_INPUT);
    open_cursor(a,&x);
    open_cursor(&b,&y);
    assert(x.id==y.id && x.cursor==y.cursor && x.session!=y.session);
    DictionaryPlan copy=x;
    assert(dictionary_fetch(&copy,1)==PACKAGE_INPUT && dictionary_release(&copy)==PACKAGE_INPUT);
    a->session=b.session;
    assert(!dictionary_describe(&x) && dictionary_execute(&x)==PACKAGE_INPUT);
    assert(dictionary_fetch(&x,1)==PACKAGE_INPUT && dictionary_close_cursor(&x)==PACKAGE_INPUT);
    assert(dictionary_release(&x)==PACKAGE_INPUT);
    a->session=x.session;
    assert(dictionary_fetch(&x,0)==PACKAGE_INPUT && dictionary_fetch(&x,256)==PACKAGE_INPUT);
    assert(a->last==2 && b.last==2);
    assert(dictionary_fetch(&x,1)==PACKAGE_OK);
    const DictionaryBatch *first=dictionary_batch(&x);
    assert(first && first->count==1 && first->cells[3].number==INT64_MIN);
    assert(first->cells[5].length==4000 && first->cells[5].tag==DICTIONARY_TEXT);
    assert(dictionary_fetch(&y,255)==PACKAGE_OK);
    const DictionaryBatch *other=dictionary_batch(&y);
    assert(other && other->count==2 && other->cells[3].number==INT64_MAX);
    assert(other->cells[6+3].number==-1 && other->cells[6+5].length==2);
    assert(first->cells[3].number==INT64_MIN && x.cursor && y.cursor);
    assert(dictionary_fetch(&x,1)==PACKAGE_OK);
    assert(dictionary_batch(&x) && !dictionary_batch(&x)->count && x.cursor);
    assert(dictionary_close_cursor(&x)==PACKAGE_OK && !dictionary_batch(&x));
    assert(dictionary_execute(&x)==PACKAGE_OK);
    uint64_t old=x.cursor;
    assert(dictionary_execute(&x)==PACKAGE_OK && x.cursor!=old);
    assert(dictionary_fetch(&x,1)==PACKAGE_OK && dictionary_batch(&x)->count==1);
    assert(dictionary_fetch(&x,1)==PACKAGE_REJECTED && !strcmp(a->error,"NO_CURSOR"));
    assert(!dictionary_batch(&x) && !x.cursor && dictionary_describe(&x));
    assert(dictionary_fetch(&x,1)==PACKAGE_INPUT && dictionary_close_cursor(&x)==PACKAGE_INPUT);
    assert(dictionary_execute(&x)==PACKAGE_REJECTED && !strcmp(a->error,"NO_STATEMENT"));
    assert(!dictionary_describe(&x) && dictionary_release(&x)==PACKAGE_INPUT);
    assert(dictionary_batch(&y)==other && other->count==2);
    assert(dictionary_release(&y)==PACKAGE_OK && !dictionary_batch(&y));
    assert(a->last==10 && b.last==4);
    package_disconnect(&b);
}

static void block(PackageLoopback *c,BlockPlan *plan) {
    static const char sql[]="begin p.f(:s,:n); end;";
    assert(block_prepare(plan,&c->wire,c->session,sql,sizeof(sql)-1)==PACKAGE_OK);
}

static void limits(PackageLoopback *c) {
    BlockPlan call={0};
    block(c,&call);
    DictionaryPlan plans[16]={0};
    for (unsigned i=0;i<15;i++) assert(prepare(c,&plans[i])==PACKAGE_OK);
    assert(prepare(c,&plans[15])==PACKAGE_REJECTED && !strcmp(c->error,"STATEMENT_LIMIT"));
    assert(!dictionary_describe(&plans[15]));
    assert(block_release(&call,&c->wire,c->session)==PACKAGE_OK);
    assert(prepare(c,&plans[15])==PACKAGE_OK);

    DictionaryPlan *x=&plans[0],*y=&plans[1];
    assert(dictionary_execute(x)==PACKAGE_OK && dictionary_execute(y)==PACKAGE_OK);
    assert(dictionary_fetch(x,255)==PACKAGE_OK && dictionary_batch(x)->count==1);
    assert(dictionary_fetch(y,1)==PACKAGE_OK && dictionary_batch(y)->count==1);
    assert(dictionary_execute(y)==PACKAGE_REJECTED && !strcmp(c->error,"RESULT_LIMIT"));
    assert(!dictionary_batch(y) && !y->cursor && dictionary_fetch(y,1)==PACKAGE_INPUT);
    assert(dictionary_describe(y) && dictionary_batch(x) && x->cursor);
    assert(dictionary_close_cursor(x)==PACKAGE_OK);
    assert(dictionary_execute(y)==PACKAGE_OK);
    uint32_t total=0;
    const DictionaryBatch *batch;
    do {
        assert(dictionary_fetch(y,255)==PACKAGE_OK);
        batch=dictionary_batch(y);
        assert(batch);
        total+=batch->count;
    } while (batch->count==255);
    assert(total==510 && !batch->count);
    assert(dictionary_fetch(y,1)==PACKAGE_INPUT);
    for (unsigned i=0;i<16;i++) assert(dictionary_release(&plans[i])==PACKAGE_OK);
    assert(!c->blocks.plans && !c->blocks.dictionary);
}

static void define_failure(PackageLoopback *c,BlockBindings *call,const char *mode) {
    DictionaryDefines d={0};
    assert(dictionary_define_prepare(&d,&c->wire,source,sizeof(source)-1,&columns,false)==PACKAGE_OK);
    assert(dictionary_limit(&d.plan)==255);
    assert(dictionary_define_execute(&d,0,0)==PACKAGE_OK);
    struct {
        uint8_t data[6][256*8];
        uint16_t length[6][256];
    } app,saved;
    memset(&app,0x55,sizeof(app));
    DictionaryDefineId id={0};
    for (unsigned i=0;i<6;i++) {
        Buffer b={.data=app.data[i],.length=app.length[i],
                  .type=columns.columns[i].tag==DICTIONARY_NUMBER ? SQLT_INT : SQLT_CHR};
        assert(dictionary_define_by_pos(&d,i+1,&id,b,8,256,0)==PACKAGE_OK);
    }
    // All arrays can hold 256 rows. Only the projection limits this F.
    assert(dictionary_define_fetch(&d,0,2,0,0).status==PACKAGE_INPUT);
    assert(dictionary_define_fetch(&d,256,2,0,0).status==PACKAGE_INPUT);
    assert(c->last==3);
    DictionaryFetch result=dictionary_define_fetch(&d,255,2,0,0);
    assert(!result.rc && result.status==PACKAGE_OK && d.fetched==255 && d.total==255);
    assert(app.data[3][254*8]==255 && app.length[5][254]==1 && app.data[5][254*8]==0xb8);
    assert(app.length[5][255]==0x5555 && app.data[5][255*8]==0x55);
    memcpy(&saved,&app,sizeof(app));
    result=dictionary_define_fetch(&d,2,2,0,0);
    assert(result.rc==-1 && !d.fetched && d.total==255 && !memcmp(&app,&saved,sizeof(app)));
    assert(dictionary_define_fetch(&d,2,2,0,0).status==PACKAGE_INPUT && c->last==5);
    assert(!dictionary_batch(&d.plan));
    if (!strcmp(mode,"NO_CURSOR") || !strcmp(mode,"NO_STATEMENT")) {
        assert(result.status==PACKAGE_REJECTED && !strcmp(c->error,mode));
        assert(c->fd>=0 && block_bind_buffer(call,1) && block_bind_buffer(call,2));
        if (!strcmp(mode,"NO_CURSOR")) {
            assert(!d.plan.cursor && dictionary_define_buffer(&d,6));
            assert(dictionary_define_execute(&d,0,0)==PACKAGE_OK);
            result=dictionary_define_fetch(&d,2,2,0,0);
            assert(result.rc==100 && result.status==PACKAGE_OK && d.fetched==1 && d.total==1);
            assert(app.data[3][0]==1 && app.data[5][0]=='x');
            assert(dictionary_define_release(&d)==PACKAGE_OK);
        } else {
            assert(!dictionary_param_count(&d) && !dictionary_define_buffer(&d,1));
            assert(dictionary_define_execute(&d,0,0)==PACKAGE_INPUT);
            assert(dictionary_define_release(&d)==PACKAGE_INPUT);
        }
        assert(block_bind_release(call,&c->wire,c->session)==PACKAGE_OK);
    } else {
        assert(result.status==(!strcmp(mode,"eof") ? PACKAGE_TRANSPORT : PACKAGE_PROTOCOL));
        assert(c->fd<0 && !c->session && !c->blocks.plans && !c->blocks.dictionary);
        assert(!dictionary_define_buffer(&d,1) && !dictionary_param_count(&d));
        assert(!block_bind_buffer(call,1) && !block_bind_buffer(call,2));
        assert(block_bind_execute(call,&c->wire,c->session)==PACKAGE_INPUT);
        assert(dictionary_define_execute(&d,0,0)==PACKAGE_INPUT);
        assert(dictionary_define_release(&d)==PACKAGE_INPUT);
    }
}

static void failure(PackageLoopback *c,const char *mode) {
    static const char sql[]="begin p.f(:s,:n); end;";
    BlockBindings call={0};
    assert(block_bind_prepare(&call,&c->wire,c->session,sql,sizeof(sql)-1,false)==PACKAGE_OK);
    char input[2]="x";
    int32_t n=0;
    int16_t indicator=0;
    BlockBuffer text={.data=input,.type=BLOCK_SQLT_STR,.bytes=2};
    BlockBuffer number={.data=&n,.indicator=&indicator,.type=BLOCK_SQLT_INT,.bytes=4};
    BlockDescriptor s=0,out=0;
    assert(block_bind_by_name(&call,":s",&s,text)==PACKAGE_OK);
    assert(block_bind_by_pos(&call,2,&out,number)==PACKAGE_OK);
    if (!strncmp(mode,"define-",7)) {
        define_failure(c,&call,mode+7);
        return;
    }
    DictionaryPlan x={0},y={0};
    open_cursor(c,&x);
    assert(dictionary_fetch(&x,1)==PACKAGE_OK && dictionary_batch(&x)->count==1);
    PackageStatus expected=PACKAGE_PROTOCOL;
    PackageStatus status;
    if (!strcmp(mode,"X")) status=dictionary_close_cursor(&x);
    else if (!strcmp(mode,"T")) status=package_rollback(c);
    else if (!strcmp(mode,"duplicate")) status=prepare(c,&y);
    else if (!strcmp(mode,"cursor")) {
        assert(prepare(c,&y)==PACKAGE_OK);
        status=dictionary_execute(&y);
    } else if (!strcmp(mode,"budget")) {
        open_cursor(c,&y);
        assert(dictionary_fetch(&x,255)==PACKAGE_OK);
        assert(dictionary_fetch(&x,255)==PACKAGE_OK);
        assert(dictionary_fetch(&x,255)==PACKAGE_OK && x.exhausted);
        status=dictionary_fetch(&y,255);
    } else {
        if (!strcmp(mode,"timeout")) c->timeout_ms=400;
        if (!strcmp(mode,"eof") || !strcmp(mode,"timeout")) expected=PACKAGE_TRANSPORT;
        status=dictionary_fetch(&x,2);
    }
    assert(status==expected && c->fd<0 && !c->session);
    assert(!c->blocks.dictionary && !c->blocks.plans && !block_describe(&call.plan));
    assert(!block_bind_buffer(&call,1) && !block_bind_buffer(&call,2));
    assert(block_bind_by_pos(&call,2,&out,number)==PACKAGE_INPUT);
    assert(block_bind_execute(&call,&c->wire,c->session)==PACKAGE_INPUT);
    assert(!dictionary_describe(&x) && !dictionary_describe(&y));
    assert(!dictionary_batch(&x) && !dictionary_batch(&y) && !x.cursor && !y.cursor);
    assert(dictionary_fetch(&x,1)==PACKAGE_INPUT && dictionary_release(&x)==PACKAGE_INPUT);
}

int main(int argc,char **argv) {
    assert(argc==3);
    uint16_t port=(uint16_t)atoi(argv[1]);
    PackageLoopback channel;
    assert(package_connect(&channel,port,5000)==PACKAGE_OK);
    if (!strcmp(argv[2],"interleaved")) interleaved(&channel,port);
    else if (!strcmp(argv[2],"limits")) limits(&channel);
    else failure(&channel,argv[2]);
    package_disconnect(&channel);
    return 0;
}
