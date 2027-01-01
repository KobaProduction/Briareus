//! The native list API walks from the first function for every page. Build
//! a reusable ordered index once, including address spaces and externals.
use super::request::Page;
use super::*;
use serde_json::json;

const CHUNK: usize = 4096;
const MAX_INDEX_BYTES: usize = 24 * 1024 * 1024;

struct Row {
    name: Box<str>,
    address: Box<str>,
    raw: Box<[u8]>,
}

impl Row {
    fn new(value: &Value) -> Reply<Self> {
        let name = value["name"].as_str().ok_or(BAD_DATA)?;
        let address = value["address_full"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(BAD_DATA)?;
        let raw = serde_json::to_vec(value)
            .map_err(|_| BAD_DATA)?
            .into_boxed_slice();
        Ok(Self {
            name: name.to_lowercase().into(),
            address: address.to_lowercase().into(),
            raw,
        })
    }

    fn matches(&self, filter: &str) -> bool {
        if filter.is_empty() || self.name.contains(filter) || self.address.contains(filter) {
            return true;
        }
        let (space, offset) = self.address.split_once(':').unwrap_or(("", &self.address));
        let query = if let Some((expected, value)) = filter.split_once(':') {
            if space != expected {
                return false;
            }
            value
        } else {
            filter
        };
        let query = query.strip_prefix("0x").unwrap_or(query);
        !query.is_empty() && offset.contains(query)
    }
}

#[derive(Default)]
pub(super) struct Index {
    pub file_id: String,
    rows: Vec<Row>,
    bytes: usize,
}

impl Index {
    pub fn bytes(&self) -> usize {
        self.bytes + self.file_id.capacity() + self.rows.capacity() * std::mem::size_of::<Row>()
    }

    pub fn add(&mut self, values: &[Value]) -> Reply<bool> {
        for item in values {
            let row = Row::new(item)?;
            self.bytes += row.name.len() + row.address.len() + row.raw.len();
            self.rows.push(row);
            if self.bytes() > MAX_INDEX_BYTES {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn accept(&mut self, key: &Key, result: &Value) -> Reply<bool> {
        let rows = result["functions"].as_array().ok_or(BAD_DATA)?;
        if result["offset"] != self.rows.len()
            || result["limit"] != CHUNK
            || rows.len() > CHUNK
            || result["count"] != rows.len()
            || result["program"] != key.program
            || result["session_generation"] != key.generation
        {
            return Err(BAD_DATA);
        }
        self.check_file(result)?;
        self.add(rows)
    }
    fn check_file(&mut self, result: &Value) -> Reply<()> {
        let file = result["file_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(BAD_DATA)?;
        if self.file_id.is_empty() {
            self.file_id = file.to_owned()
        }
        if self.file_id != file {
            return Err(STALE);
        }
        Ok(())
    }

    pub fn page(&self, key: &Key, page: &Page) -> Reply<Value> {
        let rows = self
            .rows
            .iter()
            .filter(|row| row.matches(&page.filter))
            .skip(page.offset)
            .take(page.limit)
            .map(|row| serde_json::from_slice::<Value>(&row.raw).map_err(|_| BAD_DATA))
            .collect::<Reply<Vec<_>>>()?;
        Ok(
            json!({"offset":page.offset,"limit":page.limit,"count":rows.len(),"functions":rows,
            "program":key.program,"file_id":self.file_id,"session_generation":key.generation}),
        )
    }
}

impl EditorReads {
    fn check_page(&self, key: &Key, flight: &cache::Sender) -> Reply<()> {
        if !self.lock().current_flight(key, flight) {
            return Err(STALE);
        }
        if flight.is_closed() {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    pub(super) async fn functions(
        &self,
        key: &Key,
        catalog: &Catalog,
        flight: &cache::Sender,
    ) -> Reply<Payload> {
        let mut index = Index::default();
        loop {
            self.check_page(key, flight)?;
            let args = json!({"project_id":key.project,"program":key.program,
                "offset":index.rows.len(),"limit":CHUNK});
            let args = args.as_object().ok_or(BAD_DATA)?.clone();
            let result = self
                .dispatch(key, catalog, "list_functions_enhanced", args)
                .await?;
            if !index.accept(key, &result)? {
                return Ok(Payload::Oversize);
            }
            if result["count"] != CHUNK {
                break;
            }
        }
        Ok(Payload::Functions(index))
    }
}
