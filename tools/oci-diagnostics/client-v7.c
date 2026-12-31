// Loopback v7 cases from test-client.py. No external database or driver.
#include "altora_client.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static void run(const char *test) {
    AltoraConnection *db=NULL;
    AltoraReason result=altora_connect_v7(&db,altora_port());
    if (!strcmp(test,"hello")) {
        assert(result==AR_VERSION && !db);
        return;
    }
    assert(result==AR_OK);
    AltoraClient *plan=NULL;
    AltoraMeta m={0};
    static const unsigned char query[]="select 1 as n from dual";
    result=altora_prepare_on(&plan,db,query,sizeof(query)-1,&m);
    if (!strcmp(test,"meta")) {
        assert(result==AR_METADATA && !plan && !m.ncols);
        assert(altora_disconnect(db)==AR_CLOSED);
        return;
    }
    assert(!result);
    if (!strcmp(test,"max")) {
        assert(m.ncols==32 && m.nparams==32 && m.result[31].scale==3);
        assert(altora_close(plan)==AR_OK && altora_disconnect(db)==AR_OK);
        return;
    }
    assert(m.ncols==4 && m.nparams==1 && m.result[0].tag==ALTORA_DECIMAL);
    assert(m.result[0].precision==5 && m.result[0].scale==3 && m.result[0].wire_bytes==16);
    assert(m.result[1].tag==ALTORA_DATE && m.result[1].nullability==2);
    assert(m.column_bytes[2]==8 && m.column_bytes[3]==0);
    AltoraCell input={.exact=query};
    assert(altora_execute_select(plan,&input,1)==AR_TYPE_MISMATCH);
    input=(AltoraCell){.bytes=1,.text=(const unsigned char *)"a"};
    result=altora_execute_select(plan,&input,1);
    if (!strcmp(test,"exec")) {
        assert(result==AR_PROTOCOL);
    } else {
        assert(!result);
        int64_t numbers[8]={-1};
        uint32_t count=99;
        assert(altora_fetch(plan,2,numbers,&count)==AR_TYPE_MISMATCH && !count && numbers[0]==-1);
        AltoraCell rows[8],before[8];
        memset(rows,0x57,sizeof(rows));
        memcpy(before,rows,sizeof(rows));
        count=99;
        result=altora_fetch_cells(plan,2,rows,&count);
        if (!strcmp(test,"valid")) {
            assert(result==AR_OK && count==2);
            assert(rows[0].exact && !rows[0].text && !rows[0].bytes && !rows[0].is_null);
            for (unsigned j=0;j<16;j++) assert(rows[0].exact[j]==255);
            assert(rows[1].exact && rows[1].exact[3]==29);
            assert(!rows[2].exact && rows[2].bytes==1 && *rows[2].text=='a');
            assert(rows[3].number==-7 && !rows[3].exact);
            assert(rows[4].exact && rows[5].is_null && !rows[5].exact);
            assert(rows[6].is_null && rows[7].is_null);
            assert(altora_close(plan)==AR_OK && altora_disconnect(db)==AR_OK);
            return;
        }
        assert(!strcmp(test,"bad-frame") && result==AR_PROTOCOL && !count);
        assert(!memcmp(before,rows,sizeof(rows)));
    }
    assert(altora_disconnect(db)==AR_CLOSED);
    altora_close(plan);
}

int main(int argc,char **argv) {
    for (int i=1;i<argc;i++) run(argv[i]);
    puts("PASS v7 TCP client x86");
    return 0;
}
