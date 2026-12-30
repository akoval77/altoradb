// Win32 client against altorad. Only public client handles, no wire access.
#include "altora_client.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static AltoraReason prepare(AltoraConnection *db,AltoraClient **out,const char *sql,AltoraMeta *meta) {
    return altora_prepare_on(out,db,(const unsigned char *)sql,strlen(sql),meta);
}

static void expect_number(AltoraClient *c,int64_t expected) {
    uint32_t n;
    int64_t row;
    assert(altora_fetch(c,1,&row,&n)==AR_OK && n==1 && row==expected);
}

int main(void) {
    AltoraConnection *db;
    AltoraClient *a,*b,*other;
    AltoraMeta meta;
    const char *numbers="select :k as n from dual union all select :k+1 from dual";
    const char *texts="select 'first' as s from dual union all select 'last' from dual";
    assert(altora_connect(&db,altora_port())==AR_OK);
    assert(prepare(db,&a,numbers,&meta)==AR_OK);
    assert(meta.nparams==1 && !strcmp(meta.params[0],"K") && !meta.column_bytes[0]);
    int64_t k=8;
    assert(altora_execute(a,&k,1)==AR_OK);
    expect_number(a,8);
    assert(prepare(db,&b,texts,&meta)==AR_OK);
    assert(meta.ncols==1 && !strcmp(meta.columns[0],"S") && meta.column_bytes[0]==5);
    assert(altora_execute(b,NULL,0)==AR_OK);
    AltoraCell text;
    uint32_t n;
    assert(altora_fetch_cells(b,1,&text,&n)==AR_OK && n==1 && text.bytes==5);
    assert(prepare(db,&other,"select from dual",&meta)!=AR_OK && !other);
    expect_number(a,9);
    assert(altora_execute(a,NULL,0)==AR_BIND_COUNT);
    assert(altora_fetch_cells(a,1,&text,&n)==AR_NO_CURSOR && !n);
    k=-3;
    assert(altora_execute(a,&k,1)==AR_OK);
    expect_number(a,-3);
    assert(altora_close_cursor(a)==AR_OK && altora_close_cursor(a)==AR_OK);
    assert(altora_fetch_cells(a,1,&text,&n)==AR_NO_CURSOR && !n);
    assert(altora_execute(a,&k,1)==AR_OK);
    expect_number(a,-3);
    altora_close(a);
    assert(!memcmp(text.text,"first",5));
    // Fill this session to its server limit, then recover one slot.
    AltoraClient *plans[15];
    for (int i=0;i<15;i++) assert(prepare(db,&plans[i],numbers,&meta)==AR_OK);
    assert(prepare(db,&other,numbers,&meta)==AR_STATEMENT_LIMIT && !other);
    altora_close(plans[7]);
    assert(prepare(db,&plans[7],numbers,&meta)==AR_OK);
    assert(altora_fetch_cells(b,1,&text,&n)==AR_OK && n==1 && text.bytes==4);
    assert(!memcmp(text.text,"last",4));
    assert(altora_fetch_cells(b,1,&text,&n)==AR_OK && !n);
    assert(altora_execute(plans[0],&k,1)==AR_OK);
    assert(altora_disconnect(db)==AR_OK);
    assert(altora_fetch_cells(plans[0],1,&text,&n)==AR_CLOSED && !n);
    assert(altora_close_cursor(b)==AR_CLOSED);
    altora_close(b);
    for (int i=0;i<15;i++) {
        assert(altora_execute(plans[i],&k,1)==AR_CLOSED);
        altora_close(plans[i]);
    }
    puts("PASS shared v3 client x86");
    return 0;
}
