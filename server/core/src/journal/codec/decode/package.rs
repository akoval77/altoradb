//! Общий образ v3. Из недоверенных данных извлекаем только ключ и изменённый
//! исходник. Остальное (включая диагностику) сверяем побайтно с результатом
//! компиляции в точке журнала. Не создаём строки Error из содержимого файла.
use super::*;
use crate::{
    BindDirection, PackageInfo, PackageInvalidation, PackagePart, PackagePartInfo,
    PackageSpecification, PackageStatus,
};

const SOURCE: usize = 65_536;
const REFERENCES: usize = 4096;
const DIAGNOSTIC: usize = 1 + 63 + 8;
const DEPS: usize = 8 + 2 + REFERENCES * (2 * (1 + MAX_NAME) + 8);
const PART: usize = 8 + 1 + 4 + SOURCE + DIAGNOSTIC;
pub(super) const MIN_IMAGE: usize = 8 + 2 + 13 + 1 + 4 + 5 + 1;
pub(super) const MAX_IMAGE: usize = 8 + 1 + MAX_NAME + PART * 2 + 4 + SOURCE + 1 + DEPS;

#[derive(PartialEq, Eq)]
pub struct PackageImage {
    pub(crate) schema_id: u64,
    pub(crate) name: String,
    data: Vec<u8>,
    declared: usize,
}

impl std::fmt::Debug for PackageImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageImage")
            .field("schema_id", &self.schema_id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn name(buf: &mut Vec<u8>, s: &str) -> Result<(), Error> {
    if !valid_name(s) {
        return Err(INVALID);
    }
    buf.push(s.len() as u8);
    buf.extend_from_slice(s.as_bytes());
    Ok(())
}

fn part(buf: &mut Vec<u8>, part: &PackagePartInfo) -> Result<(), Error> {
    let status = match (part.status, part.diagnostic, part.invalidation) {
        (PackageStatus::Valid, None, None) => 1,
        (PackageStatus::Invalid, Some(_), None) => 2,
        (PackageStatus::Invalid, None, Some(PackageInvalidation::SpecificationChanged)) => 3,
        (PackageStatus::Invalid, None, Some(PackageInvalidation::TableDropped)) => 4,
        (PackageStatus::Invalid, None, Some(PackageInvalidation::SelectRevoked)) => 5,
        _ => return Err(INVALID),
    };
    let n = part.source.len();
    if !(1..=SOURCE).contains(&n) || part.source.contains('\0') || part.generation == 0 {
        return Err(INVALID);
    }
    buf.extend_from_slice(&part.generation.to_le_bytes());
    buf.push(status);
    buf.extend_from_slice(&(n as u32).to_le_bytes());
    buf.extend_from_slice(part.source.as_bytes());
    if let Some(d) = part.diagnostic {
        let code = d.error.code().as_bytes();
        if !(1..=63).contains(&code.len()) || !code.is_ascii() {
            return Err(INVALID);
        }
        buf.push(code.len() as u8);
        buf.extend_from_slice(code);
        for n in [d.line, d.column] {
            buf.extend_from_slice(&u32::try_from(n).map_err(|_| OVERFLOW)?.to_le_bytes());
        }
    }
    Ok(())
}

fn specification(
    buf: &mut Vec<u8>,
    info: &PackageInfo,
    spec: Option<&PackageSpecification>,
) -> Result<(), Error> {
    part(buf, &info.specification)?;
    let offset = buf.len();
    buf.extend_from_slice(&[0; 4]);
    if let Some(spec) = spec {
        // В образе v3/v4 нет типа результата и порядка смешанных членов.
        if !spec.functions().is_empty() {
            return Err(Error("UNSUPPORTED_JOURNAL_METADATA"));
        }
        let count = u16::try_from(spec.procedures().len()).map_err(|_| OVERFLOW)?;
        buf.extend_from_slice(&count.to_le_bytes());
        for procedure in spec.procedures() {
            name(buf, &procedure.name)?;
            if procedure.params.len() > 32 {
                return Err(INVALID);
            }
            buf.push(procedure.params.len() as u8);
            for param in &procedure.params {
                name(buf, &param.name)?;
                buf.push(match param.direction {
                    BindDirection::In => 1,
                    BindDirection::Out => 2,
                    BindDirection::InOut => return Err(INVALID),
                });
                let (tag, width) = match param.column_type {
                    ColumnType::Number => (1, 0),
                    ColumnType::Varchar2(n @ 1..=32767) => (2, n as u16),
                    _ => return Err(INVALID),
                };
                buf.push(tag);
                buf.extend_from_slice(&width.to_le_bytes());
            }
        }
        let size = buf.len() - offset - 4;
        if size > SOURCE {
            return Err(OVERFLOW);
        }
        buf[offset..offset + 4].copy_from_slice(&(size as u32).to_le_bytes());
    }
    Ok(())
}

impl PackageImage {
    pub(crate) const MIN_LEN: usize = MIN_IMAGE;
    pub(crate) fn encode(
        schema_id: u64,
        info: &PackageInfo,
        spec: Option<&PackageSpecification>,
    ) -> Result<Self, Error> {
        let mut data = schema_id.to_le_bytes().to_vec();
        name(&mut data, &info.name)?;
        specification(&mut data, info, spec)?;
        data.push(info.body.is_some() as u8);
        if let Some(body) = &info.body {
            part(&mut data, body)?;
            data.extend_from_slice(
                &body
                    .specification_generation
                    .unwrap_or_default()
                    .to_le_bytes(),
            );
            if body.dependencies.len() > REFERENCES {
                return Err(OVERFLOW);
            }
            data.extend_from_slice(&(body.dependencies.len() as u16).to_le_bytes());
            for dep in body.dependencies.iter() {
                name(&mut data, &dep.schema)?;
                name(&mut data, &dep.name)?;
                data.extend_from_slice(&dep.version.to_le_bytes());
            }
        }
        Ok(Self {
            schema_id,
            name: info.name.clone(),
            declared: data.len(),
            data,
        })
    }

    pub(crate) fn read(data: &[u8], declared: usize) -> Result<Self, Error> {
        if !(MIN_IMAGE..=MAX_IMAGE).contains(&declared) || data.len() > declared {
            return Err(INVALID);
        }
        let mut reader = Reader {
            data,
            left: declared,
        };
        let schema_id = reader.u64()?;
        if schema_id == 0 {
            return Err(INVALID);
        }
        let name = reader.name((MIN_IMAGE - 10, MAX_IMAGE - 9 - MAX_NAME))?;
        if !crate::parser::output::package::valid_package_name(&name) {
            return Err(INVALID);
        }
        Ok(Self {
            schema_id,
            name,
            data: data.to_vec(),
            declared,
        })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    pub(crate) fn matches(&self, expected: &Self, torn_header: Option<&[u8]>) -> bool {
        if self.declared != expected.data.len() || !expected.data.starts_with(&self.data) {
            return false;
        }
        // После последнего байта изменённого исходника уже известен
        // весь оставшийся образ, даже при обрыве посреди списка ссылок.
        if let Some(header) = torn_header {
            let mut crc = crc32fast::Hasher::new();
            crc.update(&header[..28]);
            crc.update(&expected.data);
            return header[28..] == crc.finalize().to_le_bytes();
        }
        true
    }

    // При смене тела до его поколения всё определено предыдущей спецификацией.
    // При смене спецификации прежнее тело может изменить только однобайтовый статус.
    pub(crate) fn source(
        &self,
        seq: u64,
        previous: Option<(&PackageInfo, Option<&PackageSpecification>)>,
    ) -> Result<(PackagePart, String), Error> {
        let key_size = 9 + self.name.len();
        let mut r = Reader {
            data: &self.data[key_size..],
            left: self.declared - key_size,
        };
        let mut old_spec = Vec::new();
        let mut tail = 1;
        if let Some((info, interface)) = previous {
            specification(&mut old_spec, info, interface)?;
            if info.body.is_some() {
                tail = Self::encode(self.schema_id, info, interface)?.data.len()
                    - key_size
                    - old_spec.len();
            }
            if interface.is_some()
                && r.data.len() < 8
                && old_spec.starts_with(r.data)
                && (old_spec.len() + 1 + 13 + 1 + 10..=old_spec.len() + 1 + PART + DEPS)
                    .contains(&r.left)
            {
                return Err(TRUNCATED);
            }
            if interface.is_some()
                && !seq
                    .to_le_bytes()
                    .starts_with(&r.data[..r.data.len().min(8)])
            {
                r.reserve_suffix(old_spec.len() + 1, (13 + 1 + 10, PART + DEPS))?;
                r.expect(&old_spec)?;
                r.expect(&[1])?;
                return r.unit(seq, PackagePart::Body, 0);
            }
        }
        r.reserve_suffix(tail, (13 + 1 + 4 + 5, PART + 4 + SOURCE))?;
        r.unit(seq, PackagePart::Specification, tail)
    }
}

impl Reader<'_> {
    fn unit(
        &mut self,
        seq: u64,
        part: PackagePart,
        tail: usize,
    ) -> Result<(PackagePart, String), Error> {
        self.expect(&seq.to_le_bytes())?;
        let status = self.byte()?;
        let (min, max) = match (status, part) {
            (1, PackagePart::Specification) => (4 + 5 + tail, 4 + SOURCE + tail),
            (2, PackagePart::Specification) => (10 + 4 + tail, DIAGNOSTIC + 4 + tail),
            (1, PackagePart::Body) => (10, DEPS),
            (2, PackagePart::Body) => (10 + 10, DIAGNOSTIC + 10),
            _ => return Err(INVALID),
        };
        let left = self.left.checked_sub(4).ok_or(INVALID)?;
        let possible = |min: usize, max: usize| {
            let lo = left.saturating_sub(max).max(1);
            let hi = left.saturating_sub(min).min(SOURCE);
            lo <= hi && fits(&self.data[..self.data.len().min(4)], lo as u64, hi as u64)
        };
        // Поколение и число ссылок занимают 10 байт. Каждая ссылка
        // добавляет две строки с длинами и номер версии, минимум 12 байт.
        let valid = if status == 1 && part == PackagePart::Body {
            possible(min, min) || possible(min + 12, max)
        } else {
            possible(min, max)
        };
        if !valid {
            return Err(INVALID);
        }
        let n = self.u32()? as usize;
        if self.data[..self.data.len().min(n)].contains(&0) {
            return Err(INVALID);
        }
        Ok((part, self.text(n, SOURCE)?))
    }
}
