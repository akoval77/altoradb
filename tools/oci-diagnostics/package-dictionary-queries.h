#ifndef ALTORA_PACKAGE_DICTIONARY_QUERIES_H
#define ALTORA_PACKAGE_DICTIONARY_QUERIES_H

#include "dictionary-wire.h"
#include <stddef.h>

enum { OBJECTS, SOURCE, ERRORS, PROCEDURES, ARGUMENTS, OBJECT_TYPE };
enum { SOURCE_BYTES=65536, MAX_FIELDS=8 };

typedef struct {
    const char *name,*user,*all;
    DictionaryDescription projection;
} Query;

#define TEXT(name,width) {name,DICTIONARY_TEXT,DICTIONARY_REQUIRED,0,0,width}
#define NUMBER(name) {name,DICTIONARY_NUMBER,DICTIONARY_REQUIRED,19,0,8}
static const Query queries[]={
    [OBJECTS]={"OBJECTS",
        "select schema_name,object_name,object_type,status from user_objects order by object_type",
        "select owner,object_name,object_type,status from sys.all_objects order by object_type",
        {4,{TEXT("SCHEMA_NAME",30),TEXT("OBJECT_NAME",30),TEXT("OBJECT_TYPE",12),TEXT("STATUS",7)}}},
    [SOURCE]={"SOURCE",
        "select * from user_source where name='STOCK_SEARCH'",
        "select * from sys.all_source where name='STOCK_SEARCH'",
        {6,{TEXT("SCHEMA_NAME",30),TEXT("NAME",30),TEXT("TYPE",12),
            NUMBER("LINE"),NUMBER("PIECE"),TEXT("TEXT",4000)}}},
    [ERRORS]={"ERRORS","select * from user_errors","select * from sys.all_errors",
        {6,{TEXT("SCHEMA_NAME",30),TEXT("NAME",30),TEXT("TYPE",12),
            NUMBER("LINE"),NUMBER("POSITION"),TEXT("TEXT",64)}}},
    [PROCEDURES]={"PROCEDURES","select * from user_procedures order by procedure_name",
        "select * from sys.all_procedures order by procedure_name",
        {3,{TEXT("SCHEMA_NAME",30),TEXT("OBJECT_NAME",30),TEXT("PROCEDURE_NAME",30)}}},
    [ARGUMENTS]={"ARGUMENTS","select * from user_arguments","select * from sys.all_arguments",
        {8,{TEXT("SCHEMA_NAME",30),TEXT("PACKAGE_NAME",30),TEXT("OBJECT_NAME",30),
            TEXT("ARGUMENT_NAME",30),NUMBER("POSITION"),TEXT("IN_OUT",6),TEXT("DATA_TYPE",8),
            {"DATA_LENGTH",DICTIONARY_NUMBER,DICTIONARY_NULLABLE,19,0,8}}}},
    [OBJECT_TYPE]={"OBJECT_TYPE","select object_type from user_objects",NULL,
        {1,{TEXT("OBJECT_TYPE",5)}}}
};
#undef TEXT
#undef NUMBER

static const char body_sql[]="select * from user_source where type='PACKAGE BODY' order by line";

#endif
