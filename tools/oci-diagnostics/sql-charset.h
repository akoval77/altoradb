#ifndef ALTORA_SQL_CHARSET_H
#define ALTORA_SQL_CHARSET_H

// Local x86 profile only. The server uses UTF-8. Unlike login fields,
// SQL may contain non-ASCII characters, including escaped literals.
enum { SQL_MAX_UTF8=65536, TEXT_MAX_UTF8=4000, PROFILE_CP=1251, PROFILE_CHARSET=171 };

static int sql_utf8(const unsigned char *sql,uint32_t bytes,bool wide,char *dest) {
    if (wide && bytes%2) return 0;
    WCHAR *w=HeapAlloc(GetProcessHeap(),0,wide ? bytes : bytes*sizeof(WCHAR));
    if (!w) return -1;
    int n;
    if (wide) {
        memcpy(w,sql,bytes);
        n=(int)bytes/2;
    } else {
        // 0x98 is undefined in Windows-1251. Refuse a lossy conversion.
        n=memchr(sql,0x98,bytes) ? 0 :
            MultiByteToWideChar(PROFILE_CP,MB_ERR_INVALID_CHARS,(const char *)sql,bytes,w,bytes);
    }
    int len=n ? WideCharToMultiByte(CP_UTF8,WC_ERR_INVALID_CHARS,w,n,dest,SQL_MAX_UTF8,NULL,NULL) : 0;
    SecureZeroMemory(w,wide ? bytes : bytes*sizeof(WCHAR));
    HeapFree(GetProcessHeap(),0,w);
    if (!len || memchr(dest,0,len)) return 0;
    dest[len]=0;
    return len;
}

// Stage conversions so an invalid cell cannot partly overwrite client arrays.
typedef struct { unsigned char *text; uint16_t bytes; } Converted;

static bool convert_cell(const AltoraCell *cell,bool wide,Buffer b,Converted *out,
                         unsigned char *scratch) {
    if (cell->is_null) return b.indicator!=NULL;
    if (!cell->bytes || cell->bytes>TEXT_MAX_UTF8) return false;
    WCHAR utf16[TEXT_MAX_UTF8];
    int units=MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,(const char *)cell->text,
                                  cell->bytes,utf16,TEXT_MAX_UTF8);
    if (!units) return false;
    int bytes;
    if (wide) {
        bytes=units*sizeof(WCHAR);
        memcpy(scratch,utf16,bytes);
    } else {
        BOOL substituted=FALSE;
        bytes=WideCharToMultiByte(PROFILE_CP,WC_NO_BEST_FIT_CHARS,utf16,units,(char *)scratch,
                                  cell->bytes,NULL,&substituted);
        if (!bytes || substituted) return false;
    }
    out->text=scratch;
    out->bytes=(uint16_t)bytes;
    return bytes+(b.type==SQLT_STR ? (wide ? 2 : 1) : 0)<=b.stride;
}
#endif
