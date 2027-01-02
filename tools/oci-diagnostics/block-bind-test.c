#include "block-bind.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static const char stock[]="begin altora.stock_search.first_available(:p1,:p2,:p3); end;";
static const uint8_t stock_reply[]={
    1,0,0,0,0,0,0,0, 5, 0,0,0,0, 3,0,0,0,
    2,'P','1', 2,'P','2', 2,'P','3',
    BLOCK_IN,0,0,0,0, BLOCK_OUT,0,0,0,0, BLOCK_OUT,0xff,0x7f,0,0
};
static const char repeated[]="begin dbms_output.put_line(:msg); dbms_output.put_line(:MSG); "
                             "if :n = 1 then dbms_output.get_line(:line,:N); end if; end;";
static const uint8_t repeated_reply[]={
    2,0,0,0,0,0,0,0, 5, 0,0,0,0, 3,0,0,0,
    3,'M','S','G', 1,'N', 4,'L','I','N','E',
    BLOCK_IN,0xff,0x7f,0,0, BLOCK_IN_OUT,0,0,0,0, BLOCK_OUT,0xff,0x7f,0,0
};

typedef struct {
    BlockSession session;
    unsigned prepares,releases;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    if (op=='P') {
        ++peer->prepares;
        const uint8_t *payload=stock_reply;
        *length=sizeof(stock_reply);
        if (size==sizeof(repeated)-1 && !memcmp(request,repeated,size)) {
            payload=repeated_reply;
            *length=sizeof(repeated_reply);
        } else assert(size==sizeof(stock)-1 && !memcmp(request,stock,size));
        assert(*length<=capacity);
        memcpy(reply,payload,*length);
    } else {
        assert(op=='R' && size==8);
        assert(!memcmp(request,stock_reply,8) || !memcmp(request,repeated_reply,8));
        ++peer->releases;
        *length=0;
    }
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *peer=context;
    block_disconnect(&peer->session);
}

static PackageWire channel(Peer *peer) {
    static const uint64_t session=11;
    peer->session=(BlockSession){peer,&session,"",NULL,NULL};
    return (PackageWire){peer,exchange,close_channel,&peer->session};
}

static void registration(bool wide) {
    Peer peer={0};
    PackageWire wire=channel(&peer);
    BlockBindings b={0};
    BlockDescriptor p1=0,p2=0,p3=0;
    int32_t last=0,id=0;
    int16_t id_ind=0,text_ind=0;
    uint16_t length=0,rcode=0;
    static unsigned char text[UINT16_MAX];
    BlockBuffer in={.data=&last,.type=BLOCK_SQLT_INT,.bytes=4};
    BlockBuffer out={.data=&id,.indicator=&id_ind,.type=BLOCK_SQLT_INT,.bytes=4};
    BlockBuffer status={text,&text_ind,&length,&rcode,BLOCK_SQLT_CHR,sizeof(text)-wide};
    assert(block_bind_by_pos(&b,1,&p1,in)==PACKAGE_INPUT);
    assert(block_bind_prepare(&b,&wire,11,stock,sizeof(stock)-1,wide)==PACKAGE_OK);
    assert(!block_bind_buffer(&b,1));
    assert(block_bind_by_pos(&b,0,&p1,in)==PACKAGE_INPUT);
    assert(block_bind_by_pos(&b,4,&p1,in)==PACKAGE_INPUT);
    assert(block_bind_by_pos(&b,1,NULL,in)==PACKAGE_INPUT);
    const char *bad[]={NULL,"",":","::p1","P","p10","P_LAST","P_ID","P_STATUS","P1 ","\xff"};
    for (unsigned i=0;i<sizeof(bad)/sizeof(*bad);i++)
        assert(block_bind_by_name(&b,bad[i],&p1,in)==PACKAGE_INPUT);
    assert(!p1 && !block_bind_buffer(&b,1));

    assert(block_bind_by_name(&b,":p3",&p3,status)==PACKAGE_OK);
    assert(block_bind_by_name(&b,"P1",&p1,in)==PACKAGE_OK);
    assert(block_bind_by_pos(&b,2,&p1,out)==PACKAGE_INPUT);
    assert(!block_bind_buffer(&b,2));
    assert(block_bind_by_pos(&b,2,&p2,out)==PACKAGE_OK);
    assert(p1 && p2 && p3 && p1!=p2 && p2!=p3 && p1!=p3);
    assert(block_bind_buffer(&b,1)->data==&last && block_bind_buffer(&b,2)->data==&id);
    const BlockBuffer *s=block_bind_buffer(&b,3);
    assert(s && s->data==text && s->indicator==&text_ind && s->length==&length &&
           s->rcode==&rcode && s->type==BLOCK_SQLT_CHR && s->bytes==sizeof(text)-wide);

    BlockDescriptor saved=p3;
    assert(block_bind_by_pos(&b,1,&p3,in)==PACKAGE_INPUT && p3==saved);
    BlockBuffer invalid=out;
    invalid.indicator=NULL;
    assert(block_bind_by_pos(&b,2,&p2,invalid)==PACKAGE_INPUT);
    invalid=in;
    invalid.data=NULL;
    assert(block_bind_by_pos(&b,1,&p1,invalid)==PACKAGE_INPUT);
    const uint32_t sizes[]={3,5,7,9};
    BlockDescriptor original=p1;
    for (unsigned i=0;i<sizeof(sizes)/sizeof(*sizes);i++) {
        invalid=in;
        invalid.bytes=sizes[i];
        assert(block_bind_by_pos(&b,1,&p1,invalid)==PACKAGE_INPUT);
        assert(p1==original && block_bind_buffer(&b,1)->bytes==4);
    }
    assert(block_bind_by_pos(&b,1,&p1,status)==PACKAGE_INPUT);
    assert(block_bind_by_pos(&b,3,&p3,out)==PACKAGE_INPUT);
    const uint16_t unsupported[]={2,6,68}; // SQLT_NUM, SQLT_VNU, SQLT_UIN
    for (unsigned i=0;i<sizeof(unsupported)/sizeof(*unsupported);i++) {
        invalid=out;
        invalid.type=unsupported[i];
        invalid.length=&length;
        assert(block_bind_by_pos(&b,1,&p1,invalid)==PACKAGE_INPUT);
    }
    invalid=status;
    invalid.length=NULL;
    assert(block_bind_by_pos(&b,3,&p3,invalid)==PACKAGE_INPUT);
    invalid.type=BLOCK_SQLT_STR;
    invalid.bytes=0;
    assert(block_bind_by_pos(&b,3,&p3,invalid)==PACKAGE_INPUT);
    invalid.bytes=65536;
    assert(block_bind_by_pos(&b,3,&p3,invalid)==PACKAGE_INPUT);
    invalid.bytes=1;
    if (wide) assert(block_bind_by_pos(&b,3,&p3,invalid)==PACKAGE_INPUT);
    assert(p3==saved && block_bind_buffer(&b,3)->length==&length);
    assert(block_bind_buffer(&b,1)->data==&last && block_bind_buffer(&b,2)->indicator==&id_ind);
    int64_t big=INT64_MAX;
    BlockBuffer number={.data=&big,.type=BLOCK_SQLT_INT,.bytes=sizeof(big)};
    assert(block_bind_by_name(&b,":p1",&p1,number)==PACKAGE_OK && p1==original);
    assert(block_bind_buffer(&b,1)->data==&big && block_bind_buffer(&b,1)->bytes==8);
    for (unsigned i=0;i<sizeof(unsupported)/sizeof(*unsupported);i++) {
        number.type=unsupported[i];
        assert(block_bind_by_pos(&b,1,&p1,number)==PACKAGE_INPUT && p1==original);
        assert(block_bind_buffer(&b,1)->type==BLOCK_SQLT_INT);
    }
    BlockBuffer replacement=invalid;
    replacement.bytes=wide ? 2 : 1;
    assert(block_bind_by_pos(&b,3,&p3,replacement)==PACKAGE_OK && p3==saved);
    assert(block_bind_buffer(&b,3)->type==BLOCK_SQLT_STR && !block_bind_buffer(&b,3)->length);

    assert(block_bind_prepare(&b,&wire,11,stock,sizeof(stock)-1,!wide)==PACKAGE_INPUT);
    assert(block_bind_release(&b,&wire,12)==PACKAGE_INPUT && block_bind_buffer(&b,3));
    assert(peer.prepares==1 && !peer.releases);
    assert(block_bind_release(&b,&wire,11)==PACKAGE_OK);
    assert(!block_bind_buffer(&b,3) && block_bind_by_pos(&b,1,&p1,in)==PACKAGE_INPUT);
    // Reuse both address and server ID. Old descriptors must not revive.
    assert(block_bind_prepare(&b,&wire,11,stock,sizeof(stock)-1,wide)==PACKAGE_OK);
    for (unsigned i=1;i<=3;i++) assert(!block_bind_buffer(&b,i));
    assert(block_bind_by_pos(&b,1,&p1,in)==PACKAGE_INPUT);
    BlockDescriptor fresh=0;
    assert(block_bind_by_pos(&b,1,&fresh,in)==PACKAGE_OK && fresh!=p1);
    assert(block_bind_by_pos(&b,1,&p1,out)==PACKAGE_INPUT);
    assert(block_bind_buffer(&b,1)->data==&last);
    assert(block_bind_release(&b,&wire,11)==PACKAGE_OK);
    assert(peer.prepares==2 && peer.releases==2);
}

static void shared_channel(void) {
    Peer peer={0};
    PackageWire wire=channel(&peer);
    BlockBindings a={0},b={0};
    assert(block_bind_prepare(&a,&wire,11,stock,sizeof(stock)-1,false)==PACKAGE_OK);
    assert(block_bind_prepare(&b,&wire,11,repeated,sizeof(repeated)-1,false)==PACKAGE_OK);
    int32_t value=0;
    int16_t indicator=0;
    char text[8]={0};
    BlockBuffer number={.data=&value,.type=BLOCK_SQLT_INT,.bytes=4};
    BlockBuffer message={.data=text,.type=BLOCK_SQLT_STR,.bytes=sizeof(text)};
    BlockDescriptor first=0,msg=0,n=0;
    assert(block_bind_by_pos(&a,1,&first,number)==PACKAGE_OK);
    assert(block_bind_by_name(&b,":mSg",&first,message)==PACKAGE_INPUT);
    assert(block_bind_by_name(&b,":mSg",&msg,message)==PACKAGE_OK);
    BlockDescriptor again=0;
    assert(block_bind_by_pos(&b,1,&again,message)==PACKAGE_OK && again==msg);
    assert(block_bind_by_pos(&b,2,&n,number)==PACKAGE_INPUT && !n);
    number.indicator=&indicator;
    assert(block_bind_by_name(&b,"n",&n,number)==PACKAGE_OK);
    assert(block_bind_buffer(&b,2)->indicator==&indicator);
    assert(peer.prepares==2 && !peer.releases);
    wire.close(wire.context);
    assert(!block_bind_buffer(&a,1) && !block_bind_buffer(&b,1));
    assert(block_bind_by_pos(&b,2,&n,number)==PACKAGE_INPUT);
    assert(block_bind_prepare(&a,&wire,11,stock,sizeof(stock)-1,false)==PACKAGE_OK);
    assert(!block_bind_buffer(&a,1) && block_bind_by_pos(&a,1,&first,number)==PACKAGE_INPUT);
    assert(block_bind_release(&a,&wire,11)==PACKAGE_OK);
    assert(peer.prepares==3 && peer.releases==1);
}

int main(void) {
    registration(false);
    registration(true);
    shared_channel();
    puts("PASS local block bind registration");
    return 0;
}
