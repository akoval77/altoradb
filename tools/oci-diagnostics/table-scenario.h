#ifndef ALTORA_TABLE_SCENARIO_H
#define ALTORA_TABLE_SCENARIO_H

// One oracle for the public v6 client and the independently loaded x86 DLL.
// The two callers implement the operations below with their own handle types.
typedef struct {
    int id;
    const char *label; // UTF-8 fixture, NULL is distinct from an empty buffer.
    int grp;
} TableRow;

enum TableOp { READ_ROWS, ADD_ROW, SET_LABEL, REMOVE_ROW, COLLIDE, SET_GROUP, READ_ALL };
static const char *const statements[]={
    "select id,label,grp from app.t order by id",
    "insert into app.t values (:id,:label,:grp)",
    "update app.t set label=:v where grp=:g",
    "delete from app.t where id=:id",
    "update app.t set id=9 where grp=7",
    "update app.t set grp=200 where id=2",
    "select * from app.t order by id"
};
static const unsigned bind_count[]={0,3,2,1,0,0,0};
static const char create8[]="create table app.t(id number primary key,label varchar2(8),grp number not null)";
static const char create16[]="create table app.t(id number primary key,label varchar2(16),grp number not null)";
static const char drop_table[]="drop table app.t";

static int plan(TablePlan *p,TableSession *db,enum TableOp op,unsigned width);
static int release(TablePlan *p);
static int execute(TablePlan *p,TableRow input,unsigned affected,const char *error);
static int next_row(TablePlan *p,const TableRow *expected); // NULL expects EOF
static int command(TableSession *db,const char *text,const char *error);
static int publish(TableSession *db);
static int undo(TableSession *db);
static int check_ddl(TableSession *a,TablePlan *reader,const TableRow *before,unsigned n);

static int is_query(unsigned op) {
    return op==READ_ROWS || op==READ_ALL;
}

static int open_rows(TablePlan *p) {
    return execute(p,(TableRow){0},0,NULL);
}

static int visible(TablePlan *p,const TableRow *rows,unsigned n) {
    EXPECT(!open_rows(p));
    for (unsigned i=0;i<n;i++) EXPECT(!next_row(p,&rows[i]));
    return next_row(p,NULL);
}

static int commit_rows(TableSession *a,TablePlan *writer,TablePlan *reader,
                       const TableRow *before,unsigned n,const TableRow *after,unsigned m) {
    EXPECT(!visible(writer,after,m));
    EXPECT(!visible(reader,before,n));
    EXPECT(!publish(a));
    return visible(reader,after,m);
}

static int lifecycle(TableSession *a,TableSession *b) {
    TablePlan writer={0},reader={0},ins={0},upd={0},del={0},conflict={0},snapshot={0};
    const TableRow initial[]={{1,"ёж",7},{2,NULL,7},{3,"x",8}};
    const TableRow changed[]={{1,"y",7},{2,"y",7},{3,"x",8}};
    const TableRow remaining[]={{1,"y",7},{3,"x",8}};
    EXPECT(!command(a,create8,NULL));
    // A sees the catalog order through *, B requests the explicit projection.
    EXPECT(!plan(&writer,a,READ_ALL,8) && !plan(&reader,b,READ_ROWS,8));
    EXPECT(!visible(&writer,NULL,0) && !visible(&reader,NULL,0));
    EXPECT(!plan(&ins,a,ADD_ROW,0) && !plan(&upd,a,SET_LABEL,0));
    EXPECT(!plan(&del,a,REMOVE_ROW,0) && !plan(&conflict,a,COLLIDE,0));
    for (unsigned i=0;i<3;i++) {
        EXPECT(!execute(&ins,initial[i],1,NULL));
        EXPECT(!commit_rows(a,&writer,&reader,initial,i,initial,i+1));
    }
    EXPECT(!execute(&upd,(TableRow){0,"y",9},0,NULL));
    EXPECT(!commit_rows(a,&writer,&reader,initial,3,initial,3));
    EXPECT(!execute(&upd,changed[0],2,NULL));
    EXPECT(!commit_rows(a,&writer,&reader,initial,3,changed,3));
    EXPECT(!execute(&conflict,(TableRow){0},0,"DUPLICATE_KEY"));
    EXPECT(!visible(&writer,changed,3) && !visible(&reader,changed,3));
    EXPECT(!execute(&del,initial[1],1,NULL));
    EXPECT(!commit_rows(a,&writer,&reader,changed,3,remaining,2));
    EXPECT(!execute(&del,initial[1],0,NULL));
    EXPECT(!commit_rows(a,&writer,&reader,remaining,2,remaining,2));

    // Keep a distinct cursor alive across both DDLs and all failed Executes.
    EXPECT(!plan(&snapshot,b,READ_ROWS,8) && !open_rows(&snapshot));
    EXPECT(!next_row(&snapshot,&remaining[0]));
    EXPECT(!command(a,drop_table,NULL));
    TablePlan absent={0};
    EXPECT(!plan(&absent,b,READ_ROWS,0)); // no table
    EXPECT(!command(a,create16,NULL));
    EXPECT(!execute(&reader,(TableRow){0},0,"STALE_TABLE"));
    EXPECT(!execute(&ins,initial[0],0,"STALE_TABLE"));
    EXPECT(!execute(&upd,changed[0],0,"STALE_TABLE"));
    EXPECT(!execute(&del,initial[0],0,"STALE_TABLE"));
    EXPECT(!next_row(&snapshot,&remaining[1]) && !next_row(&snapshot,NULL));
    EXPECT(!release(&snapshot) && !release(&reader) && !release(&writer));
    EXPECT(!release(&ins) && !release(&upd) && !release(&del) && !release(&conflict));
    return 0;
}

static int snapshots(TableSession *a,TableSession *b) {
    // The new, wider table also supplies a clean fixture for READ COMMITTED.
    TablePlan writer={0},reader={0},ins={0},old={0},own={0},upd={0};
    const TableRow original[]={{1,NULL,10},{2,NULL,20}};
    const TableRow committed[]={{1,NULL,10},{2,NULL,200}};
    const TableRow first[]={{1,"a",10},{2,NULL,200}};
    const TableRow both[]={{1,"a",10},{2,"b",200}};
    EXPECT(!plan(&writer,a,READ_ALL,16) && !plan(&reader,b,READ_ROWS,16));
    EXPECT(!visible(&writer,NULL,0) && !visible(&reader,NULL,0));
    EXPECT(!plan(&ins,a,ADD_ROW,0));
    for (unsigned i=0;i<2;i++) EXPECT(!execute(&ins,original[i],1,NULL));
    EXPECT(!commit_rows(a,&writer,&reader,NULL,0,original,2));
    EXPECT(!plan(&old,b,READ_ROWS,16) && !open_rows(&old));
    EXPECT(!next_row(&old,&original[0]));
    TablePlan change={0};
    EXPECT(!plan(&change,a,SET_GROUP,0));
    EXPECT(!execute(&change,(TableRow){0},1,NULL) && !release(&change));
    EXPECT(!commit_rows(a,&writer,&reader,original,2,committed,2));
    EXPECT(!next_row(&old,&original[1]) && !next_row(&old,NULL));

    EXPECT(!plan(&upd,a,SET_LABEL,0));
    EXPECT(!execute(&upd,first[0],1,NULL));
    EXPECT(!command(a,"savepoint keep",NULL));
    EXPECT(!execute(&upd,both[1],1,NULL));
    EXPECT(!visible(&writer,both,2) && !visible(&reader,committed,2));
    EXPECT(!plan(&own,a,READ_ROWS,16) && !open_rows(&own));
    EXPECT(!next_row(&own,&both[0]));
    EXPECT(!command(a,"rollback to keep",NULL));
    EXPECT(!visible(&writer,first,2) && !visible(&reader,committed,2));
    EXPECT(!undo(a));
    EXPECT(!visible(&writer,committed,2) && !visible(&reader,committed,2));
    EXPECT(!next_row(&own,&both[1]) && !next_row(&own,NULL));

    EXPECT(!execute(&upd,first[0],1,NULL) && !command(a,"savepoint keep",NULL));
    EXPECT(!command(a,"create table bad (","SYNTAX"));
    EXPECT(!command(a,"rollback to keep",NULL));
    EXPECT(!visible(&writer,first,2) && !visible(&reader,committed,2));
    EXPECT(!check_ddl(a,&reader,committed,2));
    EXPECT(!visible(&reader,first,2));
    EXPECT(!command(a,"rollback to keep","NO_SAVEPOINT"));
    EXPECT(!undo(a) && !visible(&writer,first,2) && !visible(&reader,first,2));
    EXPECT(!release(&own) && !release(&old) && !release(&ins) && !release(&upd));
    EXPECT(!release(&writer) && !release(&reader));
    return command(a,drop_table,NULL);
}

#endif
