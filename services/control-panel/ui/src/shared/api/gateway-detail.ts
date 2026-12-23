import { validActor, type CallActor } from "./gateway-actors"

export type RecordedJson =
  | { state: "recorded"; filtered: true; value: unknown }
  | { state: "not_recorded" | "omitted" }
export interface GatewayCallDetail {
  version: 1
  node: string
  id: number
  actor?: CallActor | null
  request: RecordedJson
  response: RecordedJson
  signature?: string | null
  summary?: { id: number; service: string; tool: string | null; occurred_at_ms: number; phase: string; http_status: number | null; mcp_outcome: string | null; duration_ms: number | null }
}
function recordedPart(value: unknown): value is RecordedJson {
  if (!value || typeof value !== "object" || !("state" in value)) return false
  if (value.state === "recorded") return "filtered" in value && value.filtered === true && Object.hasOwn(value, "value")
  return (value.state === "not_recorded" || value.state === "omitted") && !Object.hasOwn(value, "value")
}
export function validDetail(value: unknown, id: number): value is GatewayCallDetail {
  if (!value || typeof value !== "object" || !("version" in value) || value.version !== 1) return false
  return "node" in value && typeof value.node === "string" && value.node.length > 0 && value.node.length <= 800
    && "id" in value && value.id === id && "request" in value && recordedPart(value.request)
    && "response" in value && recordedPart(value.response)
    && (!("actor" in value) || value.actor === null || validActor(value.actor))
    && (!("signature" in value) || value.signature == null || typeof value.signature === "string")
    && (!("summary" in value) || (value.summary != null && typeof value.summary === "object"
      && "id" in value.summary && value.summary.id === id
      && "service" in value.summary && typeof value.summary.service === "string"
      && "tool" in value.summary && (value.summary.tool === null || typeof value.summary.tool === "string")
      && "occurred_at_ms" in value.summary && typeof value.summary.occurred_at_ms === "number"
      && "phase" in value.summary && typeof value.summary.phase === "string"
      && "http_status" in value.summary && (value.summary.http_status === null || typeof value.summary.http_status === "number")
      && "mcp_outcome" in value.summary && (value.summary.mcp_outcome === null || typeof value.summary.mcp_outcome === "string")
      && "duration_ms" in value.summary && (value.summary.duration_ms === null || typeof value.summary.duration_ms === "number")))
}
