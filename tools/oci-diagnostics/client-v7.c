// Loopback v7 through v11 cases from test-client.py. No external database or driver.
#include "altora_client.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// 38-digit limits as Win32 LE limbs, with both extremes of the signed input scale.
static const uint32_t high[]={0xffffffff,0x098a223f,0x5a86c47a,0x4b3b4ca8,0x80000000};
static const uint32_t low[]={0x00000001,0xf675ddc0,0xa5793b85,0xb4c4b357,0x7fffffff};
static const unsigned char day[]={0xe8,7,2,29,23,59,59};

static void numbers(AltoraConnection *db,int allow_date) {
    static const unsigned char sql[]="update t set a=:a,b=:b,d=:d,c=:c where k=:k";
    AltoraClient *plan=NULL;
    AltoraMeta m;
    assert(altora_prepare_on(&plan,db,sql,sizeof(sql)-1,&m)==AR_OK);
    AltoraCell input[]={{.exact=(const unsigned char *)high,.bytes=20},
                        {.exact=(const unsigned char *)low,.bytes=20},
                        {.exact=day,.bytes=7},{.is_null=1},{.number=-1}};
    uint64_t changed=99;
    const AltoraCell first=input[0];
    for (unsigned n=16;n<=21;n++) {
        if (n==20) continue;
        input[0].bytes=n;
        assert(altora_execute_dml(plan,input,5,&changed)==AR_TYPE_MISMATCH && changed==99);
    }
    input[0]=first;
    input[0].text=day;
    assert(altora_execute_dml(plan,input,5,&changed)==AR_TYPE_MISMATCH && changed==99);
    input[0]=first;
    uint32_t invalid[]={0x00000000,0x098a2240,0x5a86c47a,0x4b3b4ca8,0};
    input[0].exact=(const unsigned char *)invalid;
    assert(altora_execute_dml(plan,input,5,&changed)==AR_DECIMAL_PRECISION && changed==99);
    memset(invalid,0,sizeof(invalid));
    invalid[3]=0x80000000;
    assert(altora_execute_dml(plan,input,5,&changed)==AR_DECIMAL_PRECISION && changed==99);
    input[0]=first;
    assert(altora_execute_dml(plan,input,5,&changed)==AR_DECIMAL_PRECISION && changed==99);
    input[0].exact=(const unsigned char *)invalid;
    input[0].is_null=1;
    assert(altora_execute_dml(plan,input,5,&changed)==AR_OK && changed==1);
    assert(altora_close(plan)==AR_OK);

    static const unsigned char del[]="delete from t where k=:k";
    assert(altora_prepare_on(&plan,db,del,sizeof(del)-1,&m)==AR_OK);
    if (!allow_date)
        assert(altora_execute_dml(plan,&input[2],1,&changed)==AR_TYPE_MISMATCH && changed==1);
    unsigned char key[20]={1};
    input[0]=(AltoraCell){.exact=key,.bytes=20};
    assert(altora_execute_dml(plan,input,1,&changed)==AR_OK && !changed);
    assert(altora_close(plan)==AR_OK && altora_disconnect(db)==AR_OK);

    AltoraMeta block={.kind=ALTORA_BLOCK,.nparams=1,.direction={ALTORA_IN}};
    AltoraBind slot={.direction=ALTORA_IN,.value=first};
    assert(altora_check_block(&block,&slot,1)==AR_TYPE_MISMATCH);
}

// The peer expects no E for rejected values, then the original request id.
static void dates(AltoraConnection *db,int version) {
    static const unsigned char sql[]="insert into t values (:d)";
    unsigned char wire[]={0xe8,7,2,29,23,59,59};
    AltoraClient *plan=NULL;
    AltoraMeta m;
    assert(altora_prepare_on(&plan,db,sql,sizeof(sql)-1,&m)==AR_OK);
    AltoraCell input={.exact=wire,.bytes=7};
    uint64_t changed=99;
    if (version<10) {
        AltoraCell exact={.exact=(const unsigned char *)high,.bytes=20};
        assert(altora_execute_dml(plan,&exact,1,&changed)==AR_TYPE_MISMATCH && changed==99);
    }
    if (version<9) {
        assert(altora_execute_dml(plan,&input,1,&changed)==AR_TYPE_MISMATCH && changed==99);
    } else {
        input.bytes=6;
        assert(altora_execute_dml(plan,&input,1,&changed)==AR_TYPE_MISMATCH && changed==99);
        input.bytes=7;
        input.text=wire;
        assert(altora_execute_dml(plan,&input,1,&changed)==AR_TYPE_MISMATCH && changed==99);
        input.text=NULL;
        wire[6]=60;
        assert(altora_execute_dml(plan,&input,1,&changed)==AR_INVALID_DATE && changed==99);
        wire[6]=59;
        assert(altora_execute_dml(plan,&input,1,&changed)==AR_OK && changed==1);
        input.is_null=1;
        wire[6]=60; // An indicator must suppress the previous value.
        assert(altora_execute_dml(plan,&input,1,&changed)==AR_OK && changed==1);
    }
    assert(altora_close(plan)==AR_OK && altora_disconnect(db)==AR_OK);
}

static void run(int version,int extensions,const char *test) {
    AltoraConnection *db=NULL;
    int allow_date=version==11 && (extensions<0 || (extensions&ALTORA_DATE_FILTER));
    AltoraReason result=extensions>=0 ? altora_connect_v11_extensions(&db,altora_port(),extensions)
                        : version==11 ? altora_connect_v11(&db,altora_port())
                        : version==10 ? altora_connect_v10(&db,altora_port())
                        : version==9 ? altora_connect_v9(&db,altora_port())
                        : version==8 ? altora_connect_v8(&db,altora_port())
                        : altora_connect_v7(&db,altora_port());
    if (!strcmp(test,"hello")) {
        assert(result==AR_VERSION && !db);
        return;
    }
    if (!strcmp(test,"bad-frame-hello")) {
        assert(result==AR_PROTOCOL && !db);
        return;
    }
    if (!strcmp(test,"rejected")) {
        assert(result==AR_BAD_VERSION && !db);
        return;
    }
    assert(result==AR_OK);
    if (!strcmp(test,"number-input")) {
        numbers(db,allow_date);
        return;
    }
    if (!strcmp(test,"date-input")) {
        dates(db,version);
        return;
    }
    AltoraClient *plan=NULL;
    AltoraMeta m,original;
    memset(&m,0x57,sizeof(m));
    memcpy(&original,&m,sizeof(m));
    static const unsigned char query[]="select 1 as n from dual";
    result=altora_prepare_on(&plan,db,query,sizeof(query)-1,&m);
    if (!strcmp(test,"meta") || !strcmp(test,"bad-frame-plan")) {
        assert(result==(!strcmp(test,"meta") ? AR_METADATA : AR_PROTOCOL));
        assert(!plan && !memcmp(&original,&m,sizeof(m)));
        assert(altora_disconnect(db)==AR_CLOSED);
        return;
    }
    assert(!result);
    if (!strcmp(test,"max")) {
        assert(m.ncols==32 && m.nparams==32 && m.result[31].scale==3);
        AltoraCell cells[32];
        for (unsigned i=0;i<32;i++)
            cells[i]=(AltoraCell){.exact=(const unsigned char *)(i%2 ? low : high),.bytes=20};
        assert(altora_execute_select(plan,cells,33)==AR_INPUT);
        assert(altora_execute_select(plan,cells,32)==(version>=10 ? AR_OK : AR_TYPE_MISMATCH));
        assert(altora_close(plan)==AR_OK && altora_disconnect(db)==AR_OK);
        return;
    }
    assert(m.ncols==4 && m.nparams==1 && m.result[0].tag==ALTORA_DECIMAL);
    assert(m.result[0].precision==5 && m.result[0].scale==3 && m.result[0].wire_bytes==16);
    assert(m.result[1].tag==ALTORA_DATE && m.result[1].nullability==2);
    assert(m.column_bytes[2]==8 && m.column_bytes[3]==0);
    AltoraCell input={.exact=day,.bytes=7};
    if (!allow_date) assert(altora_execute_select(plan,&input,1)==AR_TYPE_MISMATCH);
    input=(AltoraCell){.bytes=1,.text=(const unsigned char *)"a"};
    result=altora_execute_select(plan,&input,1);
    if (!strcmp(test,"exec")) {
        assert(result==AR_PROTOCOL);
    } else {
        assert(!result);
        int64_t numbers[8],unchanged[8];
        memset(numbers,0x57,sizeof(numbers));
        memcpy(unchanged,numbers,sizeof(numbers));
        uint32_t count=99;
        assert(altora_fetch(plan,2,numbers,&count)==AR_TYPE_MISMATCH && !count);
        assert(!memcmp(unchanged,numbers,sizeof(numbers)));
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
    assert(argc>2);
    int version=atoi(argv[1]);
    assert(version>=7 && version<=11);
    const char *mask=strchr(argv[1],'/');
    if (mask) {
        AltoraConnection *db=NULL;
        assert(version==11);
        assert(altora_connect_v11_extensions(&db,altora_port(),1)==AR_INPUT && !db);
        assert(altora_connect_v11_extensions(&db,altora_port(),0x800)==AR_INPUT && !db);
    }
    for (int i=2;i<argc;i++) run(version,mask ? atoi(mask+1) : -1,argv[i]);
    printf("PASS v%s TCP client x86\n",argv[1]);
    return 0;
}
