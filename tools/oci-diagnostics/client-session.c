// Win32 client against altorad. Only public client handles, no wire access.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include "contract.h"
#include "altora_client.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static AltoraReason prepare(AltoraConnection *db,AltoraClient **out,const char *sql,AltoraMeta *meta) {
    return altora_prepare_on(out,db,(const unsigned char *)sql,strlen(sql),meta);
}

static AltoraReason ddl(AltoraConnection *db,const char *sql) {
    return altora_ddl(db,(const unsigned char *)sql,strlen(sql));
}

static AltoraReason transaction(AltoraConnection *db,const char *sql) {
    return altora_transaction(db,(const unsigned char *)sql,strlen(sql));
}

static void expect_number(AltoraClient *c,int64_t expected) {
    uint32_t n;
    int64_t row;
    assert(altora_fetch(c,1,&row,&n)==AR_OK && n==1 && row==expected);
}

static void shared_v3(void) {
    AltoraConnection *db;
    AltoraClient *a,*b,*other;
    AltoraMeta meta;
    const char *numbers="select :k as n from dual union all select :k+1 from dual";
    const char *texts="select 'first' as s from dual union all select 'last' from dual";
    assert(altora_connect(&db,altora_port())==AR_OK);
    assert(ddl(db,"drop table t")==AR_UNSUPPORTED);
    assert(transaction(db,"commit")==AR_UNSUPPORTED);
    assert(prepare(db,&other,"select 1 from PRIVATE_FIXTURE",&meta)==AR_EXPECTED_DUAL);
    assert(prepare(db,&other,"select sysdate from nls_session_parameters",&meta)==AR_UNKNOWN_NAME);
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
}

static void nullable(AltoraConnection *db) {
    AltoraClient *c;
    AltoraMeta meta;
    assert(prepare(db,&c,"select id, v$col from t_check order by id",&meta)==AR_OK);
    assert(!strcmp(meta.columns[1],"V$COL"));
    assert(altora_execute(c,NULL,0)==AR_OK);
    uint32_t n;
    AltoraCell cells[4];
    assert(altora_fetch_cells(c,2,cells,&n)==AR_OK && n==1);
    assert(!cells[0].is_null && cells[0].number==1 && cells[1].is_null);
    assert(altora_execute(c,NULL,0)==AR_OK);
    int64_t numbers[2]={-1,-2};
    assert(altora_fetch(c,1,numbers,&n)==AR_TYPE_MISMATCH && !n);
    assert(numbers[0]==-1 && numbers[1]==-2);
    altora_close(c);
}

typedef AltoraConnection TableSession;
typedef struct {
    AltoraClient *stmt;
    unsigned op;
} TablePlan;
#include "table-scenario.h"

static int plan(TablePlan *p,TableSession *db,enum TableOp op,unsigned width) {
    const unsigned kinds[]={ALTORA_SELECT,ALTORA_INSERT,ALTORA_UPDATE,ALTORA_DELETE,
                            ALTORA_UPDATE,ALTORA_UPDATE,ALTORA_SELECT};
    const char *const params[][3]={{NULL},{"ID","LABEL","GRP"},{"V","G"},{"ID"}};
    AltoraMeta m;
    AltoraReason rc=prepare(db,&p->stmt,statements[op],&m);
    if (is_query(op) && !width) {
        EXPECT(rc==AR_NO_TABLE && !p->stmt);
        return 0;
    }
    EXPECT(rc==AR_OK && p->stmt && m.kind==kinds[op]);
    EXPECT(m.nparams==bind_count[op] && m.ncols==(is_query(op) ? 3u : 0u));
    for (unsigned i=0;i<m.nparams;i++) {
        EXPECT(!strcmp(m.params[i],params[op][i]) && m.direction[i]==ALTORA_IN);
    }
    if (is_query(op)) {
        EXPECT(!strcmp(m.columns[0],"ID") && !strcmp(m.columns[1],"LABEL") && !strcmp(m.columns[2],"GRP"));
        EXPECT(!m.column_bytes[0] && m.column_bytes[1]==width && !m.column_bytes[2]);
    }
    p->op=op;
    return 0;
}

static int release(TablePlan *p) {
    return altora_close(p->stmt);
}

static int execute(TablePlan *p,TableRow input,unsigned affected,const char *error) {
    AltoraReason rc;
    if (is_query(p->op)) rc=altora_execute(p->stmt,NULL,0);
    else {
        AltoraCell cells[]={{.number=input.id},
            {.text=(const unsigned char *)input.label,.is_null=!input.label,
             .bytes=input.label ? strlen(input.label) : 0},{.number=input.grp}};
        uint64_t count=UINT64_MAX;
        rc=altora_execute_dml(p->stmt,cells+(p->op==SET_LABEL),bind_count[p->op],&count);
        EXPECT(count==(error ? UINT64_MAX : affected));
    }
    EXPECT(error ? !strcmp(altora_reason(rc),error) : rc==AR_OK);
    return 0;
}

static int next_row(TablePlan *p,const TableRow *expected) {
    AltoraCell cells[3];
    uint32_t n;
    EXPECT(altora_fetch_cells(p->stmt,1,cells,&n)==AR_OK && n==(unsigned)(expected!=NULL));
    if (expected) {
        EXPECT(!cells[0].is_null && cells[0].number==expected->id);
        EXPECT(!cells[2].is_null && cells[2].number==expected->grp);
        EXPECT(cells[1].is_null==!expected->label);
        if (expected->label) {
            EXPECT(cells[1].text && cells[1].bytes==strlen(expected->label));
            EXPECT(!memcmp(cells[1].text,expected->label,cells[1].bytes));
        }
    }
    return 0;
}

static int command(TableSession *db,const char *text,const char *error) {
    int catalog=!strncmp(text,"create ",7) || !strncmp(text,"drop ",5);
    AltoraReason rc=catalog ? ddl(db,text) : transaction(db,text);
    EXPECT(error ? !strcmp(altora_reason(rc),error) : rc==AR_OK);
    return 0;
}

static int publish(TableSession *db) { return transaction(db,"commit"); }
static int undo(TableSession *db) { return transaction(db,"rollback"); }

static int check_ddl(TableSession *a,TablePlan *reader,const TableRow *before,unsigned n) {
    // D has no prepare phase on the wire.
    EXPECT(!visible(reader,before,n));
    return command(a,create16,"TABLE_EXISTS");
}

static void table_lifecycle(AltoraConnection *a) {
    AltoraConnection *b;
    assert(altora_connect_v6(&b,altora_port())==AR_OK);
    assert(!lifecycle(a,b) && !snapshots(a,b));

    // Additional public client contract checks, independent of the DLL.
    AltoraClient *ins,*del,*query,*other;
    AltoraMeta m;
    const char *insert=statements[ADD_ROW],*select=statements[READ_ROWS];
    assert(ddl(a,create8)==AR_OK);
    assert(prepare(b,&query,select,&m)==AR_OK && m.column_bytes[1]==8);
    assert(prepare(a,&ins,insert,&m)==AR_OK);
    assert(prepare(a,&del,statements[REMOVE_ROW],&m)==AR_OK);
    AltoraCell row[]={{.number=1},{.text=(const unsigned char *)"ёж",.bytes=4},{.number=7}};
    AltoraCell result[9];
    uint32_t n;
    uint64_t count=42;
    assert(altora_execute(ins,NULL,0)==AR_UNSUPPORTED);
    assert(altora_execute_block(ins,NULL,0)==AR_UNSUPPORTED);
    assert(altora_close_cursor(ins)==AR_UNSUPPORTED);
    assert(altora_execute_dml(query,NULL,0,&count)==AR_UNSUPPORTED && count==42);
    assert(altora_execute_dml(ins,row,3,&count)==AR_OK && count==1);
    assert(altora_fetch_cells(ins,1,result,&n)==AR_NO_CURSOR && !n);
    assert(ddl(b,"drop table app.t")==AR_WRITE_BUSY);
    assert(altora_execute(query,NULL,0)==AR_OK);
    assert(altora_fetch_cells(query,3,result,&n)==AR_OK && !n);
    assert(transaction(a,"savepoint s")==AR_OK);
    assert(altora_execute_dml(del,row,1,&count)==AR_OK && count==1);
    assert(transaction(a,"rollback to s")==AR_OK);
    assert(transaction(a,"commit")==AR_OK);
    assert(transaction(a,"rollback to s")==AR_NO_SAVEPOINT);
    assert(altora_execute(query,NULL,0)==AR_OK);
    assert(altora_fetch_cells(query,3,result,&n)==AR_OK && n==1);
    assert(result[0].number==1 && result[1].bytes==4 && !memcmp(result[1].text,row[1].text,4));
    // Keep the multi-row v6 batch with a NULL in the middle.
    row[0].number=2;
    row[1]=(AltoraCell){.is_null=1};
    assert(altora_execute_dml(ins,row,3,&count)==AR_OK && count==1);
    row[0].number=3;
    row[1]=(AltoraCell){.text=(const unsigned char *)"x",.bytes=1};
    row[2].number=8;
    assert(altora_execute_dml(ins,row,3,&count)==AR_OK && count==1);
    assert(transaction(a,"commit")==AR_OK);
    assert(altora_execute(query,NULL,0)==AR_OK);
    assert(altora_fetch_cells(query,3,result,&n)==AR_OK && n==3 && result[4].is_null);
    altora_close(query);
    altora_close(del);
    altora_close(ins);
    assert(ddl(a,drop_table)==AR_OK);
    assert(ddl(a,"create table app.t(id number primary key,label varchar2(4000),grp number)")==AR_OK);
    unsigned char large[4000];
    memset(large,'x',sizeof(large));
    row[1]=(AltoraCell){.text=large,.bytes=sizeof(large)};
    assert(prepare(a,&ins,insert,&m)==AR_OK);
    assert(prepare(a,&query,select,&m)==AR_OK && m.column_bytes[1]==sizeof(large));
    assert(altora_execute_dml(ins,row,3,&count)==AR_OK && count==1);
    assert(altora_execute(query,NULL,0)==AR_OK);
    assert(altora_fetch_cells(query,1,result,&n)==AR_OK && n==1 && result[1].bytes==sizeof(large));
    assert(!memcmp(result[1].text,large,sizeof(large)));
    assert(ddl(a,"drop table")==AR_SYNTAX);
    assert(transaction(a,"rollback")==AR_OK);
    assert(altora_execute(query,NULL,0)==AR_OK);
    assert(altora_fetch_cells(query,1,result,&n)==AR_OK && !n);
    altora_close(query);
    altora_close(ins);
    assert(prepare(b,&other,insert,&m)==AR_OK);
    assert(altora_disconnect(b)==AR_OK);
    assert(altora_execute_dml(other,row,3,&count)==AR_CLOSED);
    altora_close(other);
    assert(ddl(a,"drop table app.t")==AR_OK);
}

static void check_output(AltoraBind *out,const unsigned char *text,uint32_t bytes) {
    AltoraCell line=out[0].value, status=out[1].value;
    assert(!status.is_null && !status.text && status.number==(text==NULL));
    assert(line.bytes==bytes && line.is_null==(text==NULL));
    if (text) assert(line.text && !memcmp(line.text,text,bytes));
    else assert(!line.text);
}

static void oversized_block(AltoraConnection *db,const unsigned char *large) {
    char sql[1200]="begin ";
    AltoraBind in[32];
    for (int i=0;i<32;i++) {
        sprintf(sql+strlen(sql),"dbms_output.put_line(:s%d);",i);
        in[i]=(AltoraBind){.direction=ALTORA_IN,.value={.text=large,.bytes=32767}};
    }
    strcat(sql," end;");
    AltoraClient *c;
    AltoraMeta meta;
    assert(prepare(db,&c,sql,&meta)==AR_OK && meta.nparams==32);
    assert(altora_execute_block(c,in,32)==AR_FRAME_SIZE);
    altora_close(c);
}

static void shared_v6(void) {
    static const unsigned char msg[]="ёж🌍";
    const uint32_t bytes=sizeof(msg)-1;
    AltoraConnection *db;
    AltoraClient *query,*setup,*put,*get,*both;
    AltoraMeta meta;
    assert(altora_connect_v6(&db,altora_port())==AR_OK);
    assert(prepare(db,&query,"select :k as n from dual union all select :k+1 from dual",&meta)==AR_OK);
    assert(meta.kind==ALTORA_SELECT && meta.ncols==1 && meta.nparams==1);
    assert(!strcmp(meta.params[0],"K") && !meta.column_bytes[0]);
    assert(meta.direction[0]==ALTORA_IN && !meta.param_bytes[0]);
    int64_t k=-4294967297LL;
    assert(altora_execute(query,&k,1)==AR_OK);
    expect_number(query,k);
    assert(altora_execute_block(query,NULL,0)==AR_UNSUPPORTED);
    nullable(db);
    table_lifecycle(db);

    assert(prepare(db,&setup,"begin sys.dbms_output.enable; end;",&meta)==AR_OK);
    assert(meta.kind==ALTORA_BLOCK && !meta.ncols && !meta.nparams);
    assert(altora_check_block(&meta,NULL,0)==AR_OK);
    assert(altora_check_block(&meta,NULL,1)==AR_INPUT);
    assert(altora_execute_block(setup,NULL,0)==AR_OK);
    altora_close(setup);
    assert(prepare(db,&put,"begin dbms_output.put_line(:msg); end;",&meta)==AR_OK);
    assert(meta.kind==ALTORA_BLOCK && !meta.ncols && meta.nparams==1);
    assert(!strcmp(meta.params[0],"MSG") && meta.direction[0]==ALTORA_IN && meta.param_bytes[0]==32767);
    assert(prepare(db,&get,"begin sys.dbms_output.get_line(:s,:rc); end;",&meta)==AR_OK);
    assert(meta.kind==ALTORA_BLOCK && !meta.ncols && meta.nparams==2);
    assert(!strcmp(meta.params[0],"S") && meta.direction[0]==ALTORA_OUT && meta.param_bytes[0]==32767);
    assert(!strcmp(meta.params[1],"RC") && meta.direction[1]==ALTORA_OUT && !meta.param_bytes[1]);
    assert(altora_execute(get,NULL,0)==AR_UNSUPPORTED);
    assert(altora_close_cursor(get)==AR_UNSUPPORTED);
    uint32_t n=7;
    AltoraCell row;
    assert(altora_fetch_cells(get,1,&row,&n)==AR_NO_CURSOR && !n);
    AltoraBind probe[2]={{.direction=ALTORA_OUT,.capacity=16},{.direction=ALTORA_OUT,.capacity=4}};
    assert(altora_check_block(&meta,probe,2)==AR_OK);
    AltoraMeta malformed=meta;
    malformed.param_bytes[0]=UINT32_MAX;
    assert(altora_check_block(&malformed,probe,2)==AR_METADATA);
    malformed=meta;
    malformed.direction[1]=0;
    assert(altora_check_block(&malformed,probe,2)==AR_METADATA);
    AltoraBind in={.direction=ALTORA_IN,.value={.number=42}};
    assert(altora_execute_block(put,&in,1)==AR_TYPE_MISMATCH);
    in.value=(AltoraCell){.text=(const unsigned char *)"a\0b",.bytes=3};
    assert(altora_execute_block(put,&in,1)==AR_BAD_ENCODING);
    in.value=(AltoraCell){.text=msg,.bytes=bytes-1};
    assert(altora_execute_block(put,&in,1)==AR_BAD_ENCODING);
    static unsigned char large[32768];
    memset(large,'x',sizeof(large));
    oversized_block(db,large);
    in.value=(AltoraCell){.text=large,.bytes=sizeof(large)};
    assert(altora_execute_block(put,&in,1)==AR_STRING_LENGTH);
    in.value.bytes--;
    assert(altora_execute_block(put,&in,1)==AR_ORU_10027);
    assert(!strcmp(altora_reason(AR_ORU_10027),"ORU-10027"));
    in.value=(AltoraCell){.text=msg,.bytes=bytes};
    assert(altora_execute_block(put,&in,1)==AR_OK);
    assert(in.value.text==msg && in.value.bytes==bytes);
    in.value=(AltoraCell){.is_null=1};
    assert(altora_execute_block(put,&in,1)==AR_OK);
    altora_close(put);

    AltoraBind out[]={{.direction=ALTORA_OUT,.capacity=bytes-1,.value={.number=77}},
                      {.direction=ALTORA_IN,.capacity=4,.value={.number=88}}};
    assert(altora_execute_block(get,out,1)==AR_BIND_COUNT);
    assert(altora_execute_block(get,out,2)==AR_BIND_DIRECTION);
    out[1].direction=ALTORA_OUT;
    assert(altora_execute_block(get,out,2)==AR_OUT_CAPACITY);
    assert(out[0].value.number==77 && out[1].value.number==88);
    out[0].capacity=bytes;
    out[1].capacity=3;
    assert(altora_execute_block(get,out,2)==AR_OUT_CAPACITY);
    out[1].capacity=4;
    assert(altora_execute_block(get,out,2)==AR_OK);
    expect_number(query,k+1);
    check_output(out,msg,bytes);
    out[0].capacity=UINT32_MAX;
    assert(altora_execute_block(get,out,2)==AR_OK);
    check_output(out,(const unsigned char *)"",0);
    assert(altora_execute_block(get,out,2)==AR_OK);
    check_output(out,NULL,0);

    assert(prepare(db,&both,"begin if :rc = 1 then dbms_output.put_line(:s); "
                   "dbms_output.get_line(:S,:RC); end if; end;",&meta)==AR_OK);
    assert(meta.nparams==2 && meta.direction[0]==ALTORA_IN_OUT && !meta.param_bytes[0]);
    assert(meta.direction[1]==ALTORA_IN_OUT && meta.param_bytes[1]==32767);
    AltoraBind io[]={{.direction=ALTORA_IN_OUT,.capacity=4,.value={.number=k}},
                     {.direction=ALTORA_IN_OUT,.capacity=bytes,.value={.text=msg,.bytes=bytes}}};
    assert(altora_execute_block(both,io,2)==AR_OUT_CAPACITY);
    io[0].capacity=8;
    io[1].capacity=bytes-1;
    assert(altora_execute_block(both,io,2)==AR_OUT_CAPACITY);
    io[1].capacity=bytes;
    assert(altora_execute_block(both,io,2)==AR_OK && io[0].value.number==k);
    // Reuse the previous result directly as an input on the same statement.
    io[0].value.number=1;
    assert(altora_execute_block(both,io,2)==AR_OK);
    assert(io[0].value.number==0 && !io[0].value.is_null && io[1].value.bytes==bytes);
    assert(!memcmp(io[1].value.text,msg,bytes));
    io[1].value=(AltoraCell){.text=msg,.bytes=0};
    assert(altora_execute_block(both,io,2)==AR_OK && io[1].value.is_null);
    altora_close(both);
    assert(altora_execute(query,&k,1)==AR_OK);
    expect_number(query,k);
    assert(altora_execute(query,NULL,0)==AR_BIND_COUNT);
    assert(altora_fetch_cells(query,1,&row,&n)==AR_NO_CURSOR && !n);
    assert(altora_execute(query,&k,1)==AR_OK);
    expect_number(query,k);
    assert(altora_close_cursor(query)==AR_OK);
    assert(altora_disconnect(db)==AR_OK);
    assert(altora_execute_block(get,out,2)==AR_CLOSED);
    altora_close(get);
    altora_close(query);
    puts("PASS shared v6 client x86");
}

int main(void) {
    shared_v3();
    shared_v6();
    return 0;
}
