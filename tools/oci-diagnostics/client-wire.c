// Synthetic peer in test-client.py. Each argument starts a fresh TCP session.
#include "altora_client.h"
#include <assert.h>
#include <string.h>
#include <stdio.h>

static void check(const char *test) {
    static const unsigned char sql[]="select 7 as n, 'abc' as s from dual";
    AltoraMeta meta={0};
    AltoraClient *client=NULL;
    if (!strcmp(test,"legacy")) {
        assert(altora_prepare(&client,altora_port(),sql,sizeof(sql)-1,&meta)==AR_TYPE_MISMATCH);
        assert(!client);
        return;
    }
    AltoraReason reason=altora_prepare_typed(&client,altora_port(),sql,sizeof(sql)-1,&meta);
    if (!strcmp(test,"metadata")) {
        assert(reason==AR_METADATA && !client);
        return;
    }
    assert(reason==AR_OK && client && meta.ncols==2 && !meta.nparams);
    assert(!meta.column_bytes[0] && meta.column_bytes[1]==4);
    assert(altora_execute(client,NULL,0)==AR_OK);
    uint32_t received=42;
    int64_t numbers[4]={-1};
    assert(altora_fetch(client,2,numbers,&received)==AR_TYPE_MISMATCH);
    assert(!received && numbers[0]==-1);
    AltoraCell cells[4]={{.number=-1}};
    reason=altora_fetch_cells(client,2,cells,&received);
    if (!strcmp(test,"valid")) {
        assert(reason==AR_OK && received==2);
        assert(cells[0].number==7 && !cells[0].is_null && !cells[0].text);
        assert(cells[1].bytes==4 && !cells[1].is_null && !memcmp(cells[1].text,"\xf0\x9f\x8c\x8d",4));
        assert(cells[2].number==-3 && cells[3].is_null && !cells[3].text && !cells[3].bytes);
    } else {
        assert(!strcmp(test,"protocol"));
        assert(reason==AR_PROTOCOL && !received && cells[0].number==-1);
        assert(altora_fetch_cells(client,2,cells,&received)==AR_CLOSED && !received);
    }
    altora_close(client);
}

static void shared(const char *test) {
    static const unsigned char sql[]="select 7 as n from dual";
    AltoraConnection *db;
    AltoraReason err=altora_connect(&db,altora_port());
    if (!strcmp(test,"hello")) {
        assert(err==AR_VERSION && !db);
        return;
    }
    assert(err==AR_OK);
    AltoraClient *a,*b,*extra;
    AltoraMeta meta;
    assert(altora_prepare_on(&a,db,sql,sizeof(sql)-1,&meta)==AR_OK);
    assert(altora_execute(a,NULL,0)==AR_OK);
    err=altora_prepare_on(&b,db,sql,sizeof(sql)-1,&meta);
    uint32_t n=42;
    int64_t row=-1;
    if (!strcmp(test,"plan") || !strcmp(test,"meta")) {
        assert(!b && err==(!strcmp(test,"meta") ? AR_METADATA : AR_PROTOCOL));
    } else {
        assert(err==AR_OK);
        err=altora_execute(b,NULL,0);
        if (!strcmp(test,"cursor")) {
            assert(err==AR_PROTOCOL);
        } else if (!strcmp(test,"execute-eof")) {
            assert(err==AR_TRANSPORT);
        } else if (!strcmp(test,"release-eof")) {
            assert(err==AR_OK);
            altora_close(b);
            b=NULL;
        } else {
            assert(err==AR_OK);
            err=altora_fetch(b,1,&row,&n);
            if (!strcmp(test,"success")) {
                assert(err==AR_OK && n==1 && row==7);
                altora_close(b);
                assert(altora_close_cursor(a)==AR_OK);
                assert(altora_disconnect(db)==AR_OK);
                altora_close(a);
                return;
            }
            assert(err==(!strcmp(test,"eof") ? AR_TRANSPORT : AR_PROTOCOL));
            assert(!n && row==-1);
        }
        if (b) assert(altora_execute(b,NULL,0)==AR_CLOSED);
    }
    assert(altora_prepare_on(&extra,db,sql,sizeof(sql)-1,&meta)==AR_CLOSED && !extra);
    assert(altora_fetch(a,1,&row,&n)==AR_CLOSED && !n && row==-1);
    assert(altora_execute(a,NULL,0)==AR_CLOSED && altora_close_cursor(a)==AR_CLOSED);
    altora_close(a);
    assert(altora_disconnect(db)==AR_CLOSED);
    altora_close(b);
}

int main(int argc,char **argv) {
    for (int i=1;i<argc;i++) {
        if (!strncmp(argv[i],"v3-",3)) shared(argv[i]+3);
        else check(argv[i]);
    }
    puts("PASS typed TCP client x86");
    return 0;
}
