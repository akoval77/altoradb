// Общая синтетическая схема для вызовов в ядре и по TCP.
pub const STOCK: &str =
    "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))";
pub const QUEUE: &str = concat!(
    "create table altora.pick_request(request_id number primary key, ",
    "stock_id number not null, need number not null, zone varchar2(16) not null)"
);
pub const SEED: [&str; 2] = [
    "insert into altora.stock values (1,7,2,'юг')",
    "insert into altora.stock values (2,8,0,'север')",
];
pub const SUBMIT: &str = "begin altora.pick_api.submit(:req,:id,:need,:status); end;";
pub const ONCE: &str = "begin altora.pick_api.submit_once(:req,:id,:need,:status); end;";

const PARAMS: &str = "(p_request in number, p_id in number,
                       p_need in number, p_status out varchar2(16))";
const ORIGINAL: &str = "
    v_bin altora.stock%rowtype;
    v_zone altora.pick_request.zone%type;
  begin
    if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
       or p_need is null or p_need <= 0 then
      p_status := 'ввод';
    else
      select * into v_bin from altora.stock where id = p_id;
      if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
         or v_bin.held < 0 or v_bin.held > v_bin.qty then
        p_status := 'сверка';
      elsif v_bin.qty - v_bin.held < p_need then
        p_status := 'мало';
      elsif v_bin.zone is null then
        p_status := 'без зоны';
      else
        v_zone := v_bin.zone;
        insert into altora.pick_request values (p_request, p_id, p_need, v_zone);
        p_status := 'очередь';
      end if;
    end if;
  exception
    when no_data_found then p_status := 'пропуск';
    when too_many_rows then p_status := 'дубль';
  end submit;";

// Первая проверка и чтение в обработчике видят разные снимки.
// После вложенного WHEN повторный RAISE относится к дубликату ключа.
const RETRY: &str = "
    v_old altora.pick_request%rowtype;
    v_bin altora.stock%rowtype;
    v_zone altora.pick_request.zone%type;
    v_found number := 1;
    v_stock number := 1;
    v_missing number := 0;
  begin
    if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
       or p_need is null or p_need <= 0 then
      p_status := 'ввод';
    else
      begin
        select * into v_old from altora.pick_request where request_id = p_request;
      exception when no_data_found then v_found := 0;
      end;
      if v_found = 1 then
        if v_old.stock_id = p_id and v_old.need = p_need then
          p_status := 'повтор';
        else
          raise dup_val_on_index;
        end if;
      else
        begin
          select * into v_bin from altora.stock where id = p_id;
        exception
          when no_data_found then v_stock := 0;
          when too_many_rows then v_stock := 2;
        end;
        if v_stock = 0 then
          p_status := 'пропуск';
        elsif v_stock = 2 then
          p_status := 'дубль';
        elsif v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
              or v_bin.held < 0 or v_bin.held > v_bin.qty then
          p_status := 'сверка';
        elsif v_bin.qty - v_bin.held < p_need then
          p_status := 'мало';
        elsif v_bin.zone is null then
          p_status := 'без зоны';
        else
          v_zone := v_bin.zone;
          begin
            insert into altora.pick_request values (p_request, p_id, p_need, v_zone);
            p_status := 'очередь';
          exception when dup_val_on_index then
            begin
              select * into v_old from altora.pick_request where request_id = p_request;
            exception when no_data_found then /* ёж */ v_missing := 1;
            end;
            if v_missing = 1 then
              raise;
            elsif v_old.stock_id = p_id and v_old.need = p_need then
              p_status := 'повтор';
            else
              raise;
            end if;
          end;
        end if;
      end if;
    end if;";

pub fn package(local: bool) -> (String, String) {
    let submit = format!("procedure submit{PARAMS}");
    let once = format!("procedure submit_once{PARAMS}");
    let spec = format!("create package altora.pick_api as {submit}; {once}; end;");
    let implementation = if local {
        format!(
            "procedure retry_local{PARAMS} is {RETRY}
             end retry_local;
             begin retry_local(p_request,p_id,p_need,p_status);"
        )
    } else {
        RETRY.into()
    };
    let body = format!(
        "create or replace package body altora.pick_api as
         {submit} as {ORIGINAL}
         {once} as {implementation}
         end submit_once;
         end pick_api;"
    );
    (spec, body)
}
