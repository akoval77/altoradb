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

int main(int argc,char **argv) {
    for (int i=1;i<argc;i++) check(argv[i]);
    puts("PASS typed TCP client x86");
    return 0;
}
