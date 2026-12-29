use super::{CoverageParameters, Hands, ProviderError, Value, json};

struct CoverageSample {
    address_count: usize,
    selected: Vec<String>,
    approximate: bool,
}

impl CoverageSample {
    async fn function_page(
        hands: &Hands,
        params: &CoverageParameters,
        offset: usize,
    ) -> Result<Value, ProviderError> {
        hands.call(
            "ghidra", "list_functions_enhanced",
            json!({"project_id":params.project_id,"program":params.program,"offset":offset,"limit":1000}),
        ).await
    }

    async fn addresses(
        hands: &Hands,
        params: &CoverageParameters,
    ) -> Result<Vec<String>, ProviderError> {
        // Count exactly the functions returned by the native iterator. Ghidra's
        // getFunctionCount can also include external functions that it does not list.
        let mut addresses = Vec::new();
        loop {
            let listing = Self::function_page(hands, params, addresses.len()).await?;
            let page = Self::validated_page(&listing, addresses.len())?;
            for item in page {
                addresses.push(Self::function_address(item)?.to_owned());
            }
            if page.len() < 1000 {
                break;
            }
        }
        let unique: std::collections::BTreeSet<_> = addresses.iter().collect();
        if unique.len() != addresses.len() {
            return Err(ProviderError::Failed);
        }
        Ok(addresses)
    }

    fn validated_page(listing: &Value, offset: usize) -> Result<&[Value], ProviderError> {
        let page = listing["functions"]
            .as_array()
            .ok_or(ProviderError::Failed)?;
        if listing["offset"] != offset
            || listing["count"] != page.len()
            || listing["limit"] != 1000
            || page.len() > 1000
            || offset + page.len() > 100_000
        {
            return Err(ProviderError::Failed);
        }
        Ok(page)
    }

    fn function_address(item: &Value) -> Result<&str, ProviderError> {
        item.get("address_full")
            .unwrap_or(&item["address"])
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 128 && !v.contains(','))
            .ok_or(ProviderError::Failed)
    }

    fn selected(addresses: &[String], approximate: bool) -> Vec<String> {
        if approximate {
            (0..50)
                .map(|index| addresses[(index * (addresses.len() - 1) + 24) / 49].clone())
                .collect()
        } else {
            addresses.to_vec()
        }
    }

    async fn load(hands: &Hands, params: &CoverageParameters) -> Result<Self, ProviderError> {
        let addresses = Self::addresses(hands, params).await?;
        let approximate = !params.full && addresses.len() > 50;
        let selected = Self::selected(&addresses, approximate);
        Ok(Self {
            address_count: addresses.len(),
            selected,
            approximate,
        })
    }

    async fn measure_batch(
        hands: &Hands,
        params: &CoverageParameters,
        batch: &[String],
    ) -> Result<Vec<Value>, ProviderError> {
        let response = hands
            .call(
                "ghidra",
                "analyze_function_completeness",
                json!({
                    "project_id":params.project_id,"program":params.program,
                    "addresses":batch.join(",")
                }),
            )
            .await?;
        let results = response["results"]
            .as_array()
            .ok_or(ProviderError::Failed)?;
        if results.len() != batch.len() || !results.iter().all(valid_score) {
            return Err(ProviderError::Failed);
        }
        Ok(results.clone())
    }

    async fn measure(
        &self,
        hands: &Hands,
        params: &CoverageParameters,
    ) -> Result<Vec<Value>, ProviderError> {
        let mut results = Vec::new();
        for batch in self.selected.chunks(20) {
            results.extend(Self::measure_batch(hands, params, batch).await?);
        }
        Ok(results)
    }
}

fn valid_score(row: &Value) -> bool {
    row["effective_score"].is_number() && row["completeness_score"].is_number()
}

struct CoverageMetrics<'a> {
    results: &'a [Value],
    scores: Vec<f64>,
    raw: Vec<f64>,
}

impl<'a> CoverageMetrics<'a> {
    fn new(results: &'a [Value]) -> Self {
        Self {
            results,
            scores: results
                .iter()
                .filter_map(|value| value["effective_score"].as_f64())
                .collect(),
            raw: results
                .iter()
                .filter_map(|value| value["completeness_score"].as_f64())
                .collect(),
        }
    }

    fn rounded(value: f64) -> f64 {
        (value * 10.0).round() / 10.0
    }

    fn average(values: &[f64]) -> f64 {
        if values.is_empty() {
            0.0
        } else {
            Self::rounded(values.iter().sum::<f64>() / values.len() as f64)
        }
    }

    fn percent(&self, count: usize) -> f64 {
        if self.scores.is_empty() {
            0.0
        } else {
            Self::rounded(count as f64 * 100.0 / self.scores.len() as f64)
        }
    }

    fn band(&self, lower: f64, upper: Option<f64>) -> usize {
        self.scores
            .iter()
            .filter(|score| **score >= lower && upper.is_none_or(|limit| **score < limit))
            .count()
    }

    fn flag(&self, name: &str) -> usize {
        self.results
            .iter()
            .filter(|value| value[name].as_bool() == Some(true))
            .count()
    }

    fn counts(&self) -> (usize, usize, usize, usize) {
        let complete = self.band(80.0, None);
        let strong = self.band(60.0, Some(80.0));
        let partial = self.band(40.0, Some(60.0));
        let low = self.scores.iter().filter(|score| **score < 40.0).count();
        (complete, strong, partial, low)
    }

    fn report(&self, params: &CoverageParameters, sample: &CoverageSample) -> Value {
        let (complete, strong, partial, low) = self.counts();
        json!({
            "project_id":params.project_id,"program":params.program,
            "total_functions":sample.address_count,
            "approximate":sample.approximate,"sample_size":sample.selected.len(),
            "evaluated_functions":self.scores.len(),
            "average_effective_score":Self::average(&self.scores),
            "average_raw_score":Self::average(&self.raw),
            "complete_80_plus":complete,"complete_80_plus_percent":self.percent(complete),
            "strong_60_79":strong,"strong_60_79_percent":self.percent(strong),
            "partial_40_59":partial,"partial_40_59_percent":self.percent(partial),
            "low_under_40":low,"low_under_40_percent":self.percent(low),
            "custom_named":self.flag("has_custom_name"),
            "plate_documented":self.flag("has_plate_comment"),
            "prototype_set":self.flag("has_prototype"),
            "return_type_resolved":self.flag("return_type_resolved")
        })
    }
}

pub async fn coverage(hands: &Hands, params: &CoverageParameters) -> Result<Value, ProviderError> {
    let sample = CoverageSample::load(hands, params).await?;
    let results = sample.measure(hands, params).await?;
    Ok(CoverageMetrics::new(&results).report(params, &sample))
}
