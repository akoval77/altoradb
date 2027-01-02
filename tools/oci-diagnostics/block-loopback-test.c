// Scripted exchanges with the synthetic loopback peer. Never print values.
#include "package-loopback.h"
#include <assert.h>
#include <stdlib.h>
#include <string.h>

static const char sql[]="begin p.f(:s,:n); end;";
static const char ddl[]="alter package p compile body";

static PackageStatus prepare(PackageLoopback *c,BlockPlan *plan) {
    return block_prepare(plan,&c->wire,c->session,sql,sizeof(sql)-1);
}

static PackageStatus run(PackageLoopback *c,BlockPlan *plan) {
    char text[256];
    memset(text,'x',sizeof(text));
    BlockBind binds[]={{.input={.tag=BLOCK_TEXT,.text=text,.length=sizeof(text)}},
                       {.capacity=8}};
    return block_execute(plan,&c->wire,c->session,binds,2);
}

static PackageStatus release(PackageLoopback *c,BlockPlan *plan) {
    return block_release(plan,&c->wire,c->session);
}

static PackageStatus compile(PackageLoopback *c) {
    PackageResult result;
    return package_ddl(&c->wire,ddl,sizeof(ddl)-1,PACKAGE_BODY,&result);
}

static void unavailable(PackageLoopback *c,BlockPlan *plan) {
    assert(!block_output(plan,1) && !block_describe(plan));
    assert(run(c,plan)==PACKAGE_INPUT && release(c,plan)==PACKAGE_INPUT);
}

static void interleaved(PackageLoopback *a,uint16_t port) {
    PackageLoopback b;
    assert(package_connect(&b,port,5000)==PACKAGE_OK);
    BlockPlan x={0},y={0};
    PackageWire wrong=a->wire;
    wrong.context=&b;
    assert(block_prepare(&x,&wrong,a->session,sql,sizeof(sql)-1)==PACKAGE_INPUT);
    assert(block_prepare(&x,&a->wire,b.session,sql,sizeof(sql)-1)==PACKAGE_INPUT);
    assert(prepare(a,&x)==PACKAGE_OK && prepare(&b,&y)==PACKAGE_OK);
    assert(x.id==y.id && x.session!=y.session);
    assert(run(&b,&x)==PACKAGE_INPUT && release(&b,&x)==PACKAGE_INPUT);
    assert(block_release(&x,&b.wire,a->session)==PACKAGE_INPUT);
    assert(run(a,&x)==PACKAGE_OK && run(&b,&y)==PACKAGE_OK);
    assert(block_output(&x,1)->number==1 && block_output(&y,1)->number==2);
    assert(compile(a)==PACKAGE_OK && package_rollback(a)==PACKAGE_OK);
    assert(run(a,&x)==PACKAGE_REJECTED && !strcmp(a->error,"ORU-10027"));
    assert(!block_output(&x,1) && block_output(&y,1)->number==2);
    assert(run(a,&x)==PACKAGE_OK && !a->error[0]);
    assert(run(a,&x)==PACKAGE_REJECTED && !strcmp(a->error,"STALE_PACKAGE"));
    assert(!block_output(&x,1) && run(a,&x)==PACKAGE_INPUT);
    assert(prepare(a,&x)==PACKAGE_INPUT && release(a,&x)==PACKAGE_OK);
    unavailable(a,&x);

    assert(prepare(a,&x)==PACKAGE_OK && run(a,&x)==PACKAGE_REJECTED);
    assert(!strcmp(a->error,"NO_STATEMENT"));
    unavailable(a,&x);
    assert(prepare(a,&x)==PACKAGE_OK && release(a,&x)==PACKAGE_OK);
    assert(package_rollback(&b)==PACKAGE_REJECTED && !strcmp(b.error,"BAD_REQUEST"));
    assert(run(&b,&y)==PACKAGE_OK && release(&b,&y)==PACKAGE_OK);
    assert(a->last==12 && b.last==5);
    assert(!a->blocks.plans && !b.blocks.plans);
    package_disconnect(&b);
}

static void loss(PackageLoopback *c,const char *mode) {
    BlockPlan x={0},y={0},z={0};
    assert(prepare(c,&x)==PACKAGE_OK && prepare(c,&y)==PACKAGE_OK);
    assert(run(c,&x)==PACKAGE_OK && run(c,&y)==PACKAGE_OK);
    assert(block_output(&x,1) && block_output(&y,1));
    PackageStatus expected=PACKAGE_PROTOCOL;
    PackageStatus status;
    if (!strcmp(mode,"G")) status=compile(c);
    else if (!strcmp(mode,"T")) status=package_rollback(c);
    else if (!strcmp(mode,"R")) status=release(c,&x);
    else if (!strcmp(mode,"P") || !strcmp(mode,"duplicate")) status=prepare(c,&z);
    else if (!strcmp(mode,"overflow")) {
        c->last=UINT64_MAX;
        status=run(c,&x);
    }
    else {
        if (!strcmp(mode,"timeout")) c->timeout_ms=400;
        if (!strcmp(mode,"timeout") || !strcmp(mode,"eof")) expected=PACKAGE_TRANSPORT;
        status=run(c,&x);
    }
    assert(status==expected && c->fd<0 && !c->session && !c->blocks.plans);
    assert(!x.id && !y.id && !z.id);
    unavailable(c,&x);
    unavailable(c,&y);
    assert(prepare(c,&x)==PACKAGE_INPUT && package_rollback(c)==PACKAGE_INPUT);
    assert(c->last==(!strcmp(mode,"overflow") ? UINT64_MAX : 5));
}

int main(int argc,char **argv) {
    assert(argc==3);
    uint16_t port=(uint16_t)atoi(argv[1]);
    PackageLoopback channel;
    assert(package_connect(&channel,port,5000)==PACKAGE_OK);
    if (!strcmp(argv[2],"interleaved")) interleaved(&channel,port);
    else loss(&channel,argv[2]);
    package_disconnect(&channel);
    return 0;
}
