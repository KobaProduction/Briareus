//! Request-local W3C propagation for native tools with owner-defined classification.
use super::*;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use std::collections::HashMap;

fn extract(parent: Option<&str>) -> Context {
    let Some(value) = parent.filter(|value| value.len() == 55 && value.starts_with("00-")) else {
        return Context::new();
    };
    let carrier = HashMap::from([("traceparent".to_owned(), value.to_owned())]);
    TraceContextPropagator::new().extract_with_context(&Context::new(), &carrier)
}

impl Telemetry {
    /// The owner completes the span through record_outcome_core inside the future.
    pub async fn in_tool_span<T>(
        &self,
        (scope, tool): (&'static str, &str),
        started: Instant,
        parent: Option<&str>,
        future: impl std::future::Future<Output = T>,
    ) -> T {
        let Some(inner) = &self.inner else {
            return future.await;
        };
        let now = SystemTime::now();
        let start = now.checked_sub(started.elapsed()).unwrap_or(now);
        let context = extract(parent);
        let span = inner
            .tracer
            .span_builder(format!("mcp.tool.{tool}"))
            .with_start_time(start)
            .start_with_context(&inner.tracer, &context);
        let active = ActiveToolTrace {
            scope,
            context: context.with_span(span),
            tracer: inner.tracer.clone(),
            response_shape: Mutex::new(None),
        };
        ACTIVE_TOOL.scope(active, future).await
    }

    /// No baggage, user metadata or tracestate crosses the provider boundary.
    pub fn traceparent(scope: &'static str) -> Option<String> {
        ACTIVE_TOOL
            .try_with(|active| {
                if active.scope != scope {
                    return None;
                }
                let mut carrier = HashMap::<String, String>::new();
                TraceContextPropagator::new().inject_context(&active.context, &mut carrier);
                carrier.remove("traceparent")
            })
            .ok()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn fixture() -> Telemetry {
        tokio::task::spawn_blocking(|| {
            Telemetry::start(TelemetryConfig {
                endpoint: "http://127.0.0.1:1".into(),
                bearer_token: String::new(),
                environment: "test".into(),
                service_name: "test".into(),
                scope: "ghidra".into(),
                namespace: "briareus".into(),
                metric_interval: std::time::Duration::from_secs(30),
            })
        })
        .await
        .unwrap()
        .unwrap()
    }

    async fn check_inner(telemetry: &Telemetry, outer: &str, start: Instant) {
        telemetry
            .in_tool_span(("ghidra", "read"), start, Some(outer), async {
                let inner = Telemetry::traceparent("ghidra").unwrap();
                assert_eq!(&outer[..35], &inner[..35]);
                assert_ne!(&outer[36..52], &inner[36..52]);
                assert!(Telemetry::traceparent("analysis-g").is_none());
            })
            .await;
    }

    #[tokio::test]
    async fn nested_hands_propagate_trace_and_restore_the_outer_scope() {
        let telemetry = fixture().await;
        let start = Instant::now();
        telemetry
            .in_tool_span(("analysis-g", "read"), start, None, async {
                let outer = Telemetry::traceparent("analysis-g").unwrap();
                assert!(Telemetry::traceparent("ghidra").is_none());
                check_inner(&telemetry, &outer, start).await;
                assert_eq!(Telemetry::traceparent("analysis-g").as_ref(), Some(&outer));
            })
            .await;
        assert!(Telemetry::traceparent("analysis-g").is_none());
        tokio::task::spawn_blocking(move || telemetry.shutdown())
            .await
            .unwrap();
    }

    #[test]
    fn only_a_valid_parent_can_join_a_remote_trace() {
        let input = "00-0123456789abcdef0123456789abcdef-1122334455667788-01";
        let parent = extract(Some(input));
        assert!(parent.span().span_context().is_remote());
        assert_eq!(
            parent.span().span_context().span_id().to_string(),
            "1122334455667788"
        );
        for bad in [
            "",
            "not a trace",
            &"0".repeat(55),
            &format!("{input}\nextra"),
        ] {
            assert!(!extract(Some(bad)).span().span_context().is_valid());
        }
    }
}
