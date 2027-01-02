// Одна и та же схема для ядра и клиента v12. Порядок реализаций отличается
// от порядка членов спецификации, результат функции не входит в список IN.
pub const STOCK: &str =
    "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))";
pub const SEED: [&str; 3] = [
    "insert into altora.stock values (1,7,2,'юг')",
    "insert into altora.stock values (2,8,8,'север')",
    "insert into altora.stock values (3,null,0,'юг')",
];
pub const SPEC: &str = "create or replace package altora.warehouse as
  function free_qty(p_id in number) return number;
  procedure read_qty(p_id in number, p_qty out number);
end warehouse;";
pub const BODY: &str = "create or replace package body altora.warehouse as
  procedure read_qty(p_id in number, p_qty out number) as
  begin
    select qty into p_qty from altora.stock where id = p_id;
  end read_qty;
  function free_qty(p_id in number) return number as
    q number;
    h number;
  begin
    if p_id is null or p_id <= 0 then return null; end if;
    select qty, held into q, h from altora.stock where id = p_id;
    if q is null or h is null or q < 0 or h < 0 or h > q then return null; end if;
    return q - h;
  exception when no_data_found then return null;
  end free_qty;
end warehouse;";
pub const CALL: &str = "begin :p1 := altora.warehouse.free_qty(:p2); end;";
pub const READ: &str = "begin altora.warehouse.read_qty(:p1,:p2); end;";
pub const CHANGE: &str = "update altora.stock set held=5 where id=1";
pub const LARGE: &str = "insert into altora.stock values (4,4294967296,0,'юг')";
pub const DUPLICATE: &str = "insert into altora.stock values (1,19,1,'север')";
