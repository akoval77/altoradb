pub(crate) const RELEASE: &str =
    "begin\r\n/*ёж*/ altora.reserve_api.release_hold(:req,:id,:changed,:free,:status); end;";
pub(crate) const PLACE_HEADER: &str =
    "procedure place(p_request in number, p_id in number, p_need in number,
    p_changed out number, p_free out number, p_status out varchar2(16))";
pub(crate) const RELEASE_HEADER: &str =
    "procedure release_hold(p_request in number, p_id in number,
    p_changed out number, p_free out number, p_status out varchar2(16))";
pub(crate) const DELETE: &str = "
    delete from altora.stock_hold
      where request_id = p_request and stock_id = p_id and need = v_need and zone = v_zone;
    v_deleted := sql%rowcount;";
pub(crate) const BODY: &str = "
    create package body altora.reserve_api as
      calls number := 0;
      miss number := 0;
      @place@ as
        v_bin altora.stock_balance%rowtype;
        v_qty number; v_old number; v_new number; v_zone varchar2(16); n number;
      begin
        p_changed := 0;
        p_free := null;
        if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
           or p_need is null or p_need <= 0 then
          p_status := 'ввод';
        else
          select * into v_bin from altora.stock_balance where id = p_id;
          if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
             or v_bin.held < 0 or v_bin.held > v_bin.qty then
            p_status := 'сверка';
          elsif v_bin.qty - v_bin.held < p_need then
            p_status := 'мало';
          elsif v_bin.zone is null then
            p_status := 'без зоны';
          else
            v_qty := v_bin.qty; v_old := v_bin.held; v_zone := v_bin.zone;
            v_new := v_old + p_need;
            update altora.stock_balance set held = v_new
              where id = p_id and qty = v_qty and held = v_old and zone = v_zone;
            n := sql%rowcount;
            p_changed := n;
            if n = 0 then p_status := 'повтор';
            else
              insert into altora.stock_hold values (p_request, p_id, p_need, v_zone);
              p_free := v_qty - v_new;
              p_status := 'резерв';
            end if;
          end if;
        end if;
      exception when no_data_found then p_status := 'пропуск';
      end place;
      @release@ as
        v_bin altora.stock_balance%rowtype;
        v_hold altora.stock_hold%rowtype;
        v_qty number; v_old number; v_new number;
        v_need number; v_zone varchar2(16);
        v_updated number; v_deleted number; ready number := 1;
        @helper@
      begin
        p_changed := 0;
        p_free := null;
        if p_request is null or p_request <= 0 or p_id is null or p_id <= 0 then
          p_status := 'ввод';
        else
          begin
            select * into v_bin from altora.stock_balance where id = p_id;
          exception when no_data_found then ready := 0; p_status := 'сверка';
          end;
          if ready = 1 then
            begin
              select * into v_hold from altora.stock_hold where request_id = p_request;
            exception when no_data_found then ready := 0; p_status := 'нет';
            end;
          end if;
          if ready = 1 then
            if v_hold.stock_id <> p_id or v_hold.need <= 0 or v_bin.held is null
               or v_bin.qty is null or v_hold.need > v_bin.held or v_bin.held > v_bin.qty then
              p_status := 'сверка';
            else
              v_need := v_hold.need; v_zone := v_hold.zone;
              v_qty := v_bin.qty; v_old := v_bin.held;
              v_new := v_old - v_need;
              calls := calls + 1;
              dbms_output.put_line('release');
              update altora.stock_balance set held = v_new
                where id = p_id and held = v_old and qty = v_qty and zone = v_zone;
              v_updated := sql%rowcount;
              if v_updated = 0 then
                p_status := 'повтор';
              else
                if miss = 1 then v_need := v_need + 1; end if;
                @delete@
                if v_deleted = 0 then raise no_data_found; end if;
                p_changed := v_deleted;
                p_free := v_qty - v_new;
                p_status := 'снято';
              end if;
            end if;
          end if;
        end if;
      end release_hold;
      procedure set_miss(n in number) as begin miss := n; end;
      procedure read_calls(n out number) as begin n := calls; end;
    end reserve_api;";
