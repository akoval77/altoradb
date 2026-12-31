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

static void blocks(const char *test) {
    static const unsigned char sql[]="select :k as n from dual";
    static const unsigned char block[]="begin dbms_output.put_line(:s); dbms_output.get_line(:s,:n); end;";
    AltoraConnection *db;
    AltoraReason err=altora_connect_v6(&db,altora_port());
    if (!strcmp(test,"hello")) {
        assert(err==AR_VERSION && !db);
        return;
    }
    assert(err==AR_OK);
    AltoraClient *query,*call=NULL;
    AltoraMeta meta;
    assert(altora_prepare_on(&query,db,sql,sizeof(sql)-1,&meta)==AR_OK);
    int64_t k=7;
    err=altora_execute(query,&k,1);
    uint32_t n=42;
    int64_t row=-1;
    if (!strcmp(test,"cursor")) {
        assert(err==AR_PROTOCOL);
    } else {
        assert(err==AR_OK);
        err=altora_prepare_on(&call,db,block,sizeof(block)-1,&meta);
        if (!strcmp(test,"meta") || !strcmp(test,"plan")) {
            assert(!call && err==(!strcmp(test,"meta") ? AR_METADATA : AR_PROTOCOL));
        } else {
            assert(err==AR_OK);
            AltoraBind slots[]={{.direction=ALTORA_IN_OUT,.capacity=4,
                                 .value={.text=(const unsigned char *)"x",.bytes=1}},
                                {.direction=ALTORA_OUT,.capacity=4}};
            assert(altora_execute_block(call,slots,2)==AR_OK);
            assert(slots[0].value.bytes==1 && *slots[0].value.text=='x');
            assert(!slots[1].value.is_null && slots[1].value.number==0);
            // A rejected second result must leave the first text and both slots intact.
            unsigned char before[sizeof(slots)];
            memcpy(before,slots,sizeof(slots));
            err=altora_execute_block(call,slots,2);
            assert(!memcmp(before,slots,sizeof(slots)) && *slots[0].value.text=='x');
            if (!strcmp(test,"oru")) {
                assert(err==AR_ORU_10028 && !strcmp(altora_reason(err),"ORU-10028"));
                assert(altora_fetch(query,1,&row,&n)==AR_OK && n==1 && row==7);
                altora_close(call);
                altora_close(query);
                assert(altora_disconnect(db)==AR_OK);
                return;
            }
            assert(err==(!strcmp(test,"eof") ? AR_TRANSPORT : AR_PROTOCOL));
            assert(altora_execute_block(call,slots,2)==AR_CLOSED);
        }
    }
    assert(altora_fetch(query,1,&row,&n)==AR_CLOSED && !n && row==-1);
    altora_close(call);
    altora_close(query);
    assert(altora_disconnect(db)==AR_CLOSED);
}

static void text_select(const char *test) {
    static const unsigned char sql[]="select cast(:s as varchar2(16)) as v,:k as n from dual";
    AltoraConnection *db;
    AltoraClient *plan=NULL;
    AltoraMeta meta;
    assert(altora_connect_v6(&db,altora_port())==AR_OK);
    assert(altora_prepare_on(&plan,db,sql,sizeof(sql)-1,&meta)==AR_OK);
    AltoraCell values[]={{.text=(const unsigned char *)"ёж",.bytes=4},{.number=-4294967297LL}};
    assert(altora_execute_select(plan,values,1)==AR_BIND_COUNT);
    AltoraReason err=altora_execute_select(plan,values,2);
    if (!strcmp(test,"success")) {
        assert(err==AR_OK);
        // Rejected locally: X must close the previous cursor, no extra E.
        values[0].bytes=3;
        assert(altora_execute_select(plan,values,2)==AR_BAD_ENCODING);
        values[0].bytes=0;
        assert(altora_execute_select(plan,values,2)==AR_OK);
        values[0].is_null=1;
        values[0].bytes=4001;
        assert(altora_execute_select(plan,values,2)==AR_OK);
        assert(altora_close(plan)==AR_OK);
        assert(altora_disconnect(db)==AR_OK);
    } else {
        assert(err==AR_PROTOCOL);
        assert(altora_execute_select(plan,values,2)==AR_CLOSED);
        altora_close(plan);
        assert(altora_disconnect(db)==AR_CLOSED);
    }
}

static void writes(const char *test) {
    static const unsigned char ddl[]="create table t(id number, s varchar2(8), a number, b number)";
    static const unsigned char sql[]="insert into t values (:i,:s,:a,:b)";
    static const unsigned char commit[]="commit";
    AltoraConnection *db;
    AltoraClient *plan=NULL;
    AltoraMeta meta;
    uint64_t affected=17;
    assert(altora_connect_v6(&db,altora_port())==AR_OK);
    assert(altora_ddl(db,NULL,1)==AR_INPUT && altora_ddl(db,ddl,65537)==AR_INPUT);
    assert(altora_transaction(db,commit,0)==AR_INPUT);
    assert(altora_transaction(db,commit,sizeof(commit))==AR_BAD_ENCODING);
    AltoraReason err=altora_ddl(db,ddl,sizeof(ddl)-1);
    if (!strcmp(test,"bad-frame-ddl")) {
        assert(err==AR_PROTOCOL);
        goto closed;
    }
    assert(err==AR_OK);
    err=altora_prepare_on(&plan,db,sql,sizeof(sql)-1,&meta);
    if (!strcmp(test,"meta")) {
        assert(err==AR_METADATA && !plan);
        goto closed;
    }
    assert(err==AR_OK && meta.kind==ALTORA_INSERT && !meta.ncols && meta.nparams==4);
    AltoraCell values[]={{.number=-4294967297LL},{.text=(const unsigned char *)"ёж",.bytes=4},
                         {.is_null=1},{.text=(const unsigned char *)""}};
    assert(altora_execute_dml(plan,NULL,4,&affected)==AR_INPUT);
    assert(altora_execute_dml(plan,values,4,NULL)==AR_INPUT);
    assert(altora_execute_dml(plan,values,33,&affected)==AR_INPUT);
    assert(altora_execute_dml(plan,values,3,&affected)==AR_BIND_COUNT);
    AltoraCell saved=values[1];
    values[1].bytes=3;
    assert(altora_execute_dml(plan,values,4,&affected)==AR_BAD_ENCODING);
    values[1].bytes=5;
    assert(altora_execute_dml(plan,values,4,&affected)==AR_BAD_ENCODING);
    values[1].bytes=4001;
    assert(altora_execute_dml(plan,values,4,&affected)==AR_STRING_LENGTH);
    values[1].text=NULL;
    assert(altora_execute_dml(plan,values,4,&affected)==AR_TYPE_MISMATCH && affected==17);
    unsigned char exact[20]={0};
    values[1]=(AltoraCell){.exact=exact,.bytes=20};
    assert(altora_execute_dml(plan,values,4,&affected)==AR_TYPE_MISMATCH && affected==17);
    values[1]=saved;
    err=altora_execute_dml(plan,values,4,&affected);
    if (!strcmp(test,"bad-frame-dml") || !strcmp(test,"eof-dml")) {
        assert(err==(!strcmp(test,"eof-dml") ? AR_TRANSPORT : AR_PROTOCOL) && affected==17);
        goto closed;
    }
    assert(err==AR_OK && affected==UINT64_MAX);
    err=altora_transaction(db,commit,sizeof(commit)-1);
    if (!strcmp(test,"bad-frame-tx") || !strcmp(test,"eof-tx")) {
        assert(err==(!strcmp(test,"eof-tx") ? AR_TRANSPORT : AR_PROTOCOL));
        goto closed;
    }
    assert(!strcmp(test,"success") && err==AR_OK);
    assert(altora_execute_dml(plan,values,4,&affected)==AR_DEADLOCK && affected==UINT64_MAX);
    assert(altora_execute_dml(plan,values,4,&affected)==AR_CANCELLED && affected==UINT64_MAX);
    assert(altora_execute_dml(plan,values,4,&affected)==AR_OK && !affected);
    assert(altora_close(plan)==AR_OK);
    assert(altora_disconnect(db)==AR_OK);
    return;
closed:
    assert(altora_ddl(db,ddl,sizeof(ddl)-1)==AR_CLOSED);
    assert(altora_transaction(db,commit,sizeof(commit)-1)==AR_CLOSED);
    if (plan) assert(altora_execute_dml(plan,NULL,0,&affected)==AR_CLOSED);
    assert(altora_disconnect(db)==AR_CLOSED);
    altora_close(plan);
}

int main(int argc,char **argv) {
    for (int i=1;i<argc;i++) {
        if (!strncmp(argv[i],"v3-",3)) shared(argv[i]+3);
        else if (!strncmp(argv[i],"dml-",4)) writes(argv[i]+4);
        else if (!strncmp(argv[i],"v6-",3)) blocks(argv[i]+3);
        else if (!strncmp(argv[i],"text-",5)) text_select(argv[i]+5);
        else check(argv[i]);
    }
    puts("PASS typed TCP client x86");
    return 0;
}
