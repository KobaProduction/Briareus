/** Isolated real-Vue acceptance fixture. No connected API, account or provider mutation. */
import { createApp, h } from "vue"
import { TooltipProvider } from "reka-ui"
import "@/app/styles.css"
import type { SettingsState, TerminalState, AnalysisState, TerminalJobState } from "@/shared/api/control-panel"

if (location.hostname !== "127.0.0.1" && location.hostname !== "server-mcp-hand") throw new Error("Synthetic localhost fixture only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const rawFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return rawFetch(input, init)
  throw new Error("Network request outside synthetic test fixture")
}
const { controlPanelApi } = await import("@/shared/api/control-panel")
const { i18n } = await import("@/shared/i18n")
const { default: ServerTerminalPage } = await import("@/pages/services/infrastructure/server/ServerTerminalPage.vue")
const { default: ConfirmationHost } = await import("@/shared/ui/ConfirmationHost.vue")
const { default: GhidraProjects } = await import("@/pages/services/analysis/ghidra/GhidraProjects.vue")
const { default: AnalyzerGPage } = await import("@/pages/services/analysis/ghidra/AnalyzerGPage.vue")
const { default: GhidraSettings } = await import("@/pages/services/analysis/ghidra/GhidraSettings.vue")
const { default: GhidraProgramWorkbench } = await import("@/pages/services/analysis/ghidra/GhidraProgramWorkbench.vue")
const { analysisApi } = await import("@/shared/api/analysis")
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T
let policy: SettingsState = {
  revision: "1",
  terminal: { max_exec_timeout_seconds: 21600, max_job_runtime_seconds: 43200, max_concurrent_processes: 16 },
  browser: { external_enabled: false, external_mcp_url: "", call_timeout_seconds: 30, auto_disconnect_enabled: false, idle_timeout_seconds: 300, profile_dir_name: "default" },
  github: { local_first_guidance: true, local_git_transport_enabled: true, remote_source_mutations_enabled: false },
  gitlab: { local_first_guidance: true, local_git_transport_enabled: true, remote_source_mutations_enabled: false },
  analysis: { idle_timeout_seconds: 900 }, analysis_error: "",
} as SettingsState
const terminal: TerminalState = {
  status: { uid: 1000, gid: 1000, groups: [], home: "/home", workspace_root: "/workspace", shell: "/bin/bash", workspaces: 1, jobs: {}, disk: { total_bytes: 4096, used_bytes: 1024, free_bytes: 3072 }, tools: {}, serial_devices: [], ssh_public_keys: [], git_configured: true },
  workspaces: [{ workspace_id: "test", path: "/workspace/test", modified_at: "2026-01-01T00:00:00Z", active_jobs: 1 }],
  jobs: [{ job_id: "fixture-job", workspace_id: "test", label: "Synthetic job", command: "echo fake", cwd: "/workspace", interactive: false, state: "completed", pid: null, exit_code: 0, signal: null, created_at: "2026-01-01T00:00:00Z", started_at: "2026-01-01T00:00:00Z", ended_at: "2026-01-01T00:00:01Z", duration_seconds: 1, output_bytes: 8, output_truncated: false, timeout_seconds: 30 }],
}
const analysis: AnalysisState = { overview: { projects: [{ project_id: "fixture-project", name: "Fixture project", group: "fixture", session: "active", worker_index: 0, path: "/test" }], workers: [{ worker_index: 0, enabled: true, running: false, queued: 0, project_id: "fixture-project" }] }, meta: {} }
const fixture = {
  started: [] as Array<{id: string; folder: string}>,
  queueOffline: false, invalidSnapshot: false, programReads: 0, selectedSave: "", partialPrograms: false,
  restarts: [] as number[], stall: false, aborted: false, releases: [] as string[],
  session: "test-session", pending: true, checks: 0,
  saves: 0, creates: 0, settingsLoads: 0, failSave: false, deferSave: false, releaseSave: () => undefined,
  failCreate: false, deferCreate: false, releaseCreate: () => undefined,
  lastCreated: "", lastSaved: {} as Record<string, unknown>,
  setLocale: (locale: "en" | "ru") => { i18n.global.locale.value = locale },
}
Object.assign(window, { terminalGhidraFixture: fixture })
controlPanelApi.settings = async () => { fixture.settingsLoads++; return clone(policy) }
controlPanelApi.updateSettings = async payload => {
  fixture.saves++
  fixture.lastSaved = clone(payload)
  if (fixture.deferSave) await new Promise<void>(resolve => { fixture.releaseSave = resolve })
  if (fixture.failSave) throw new Error("Synthetic policy refusal")
  policy = { ...clone(policy), revision: String(Number(policy.revision) + 1), terminal: { max_concurrent_processes: payload.terminal_max_concurrent_processes, max_exec_timeout_seconds: payload.terminal_max_exec_timeout_seconds, max_job_runtime_seconds: payload.terminal_max_job_runtime_seconds }, analysis: { idle_timeout_seconds: payload.reverse_idle_timeout_seconds } }
  return clone(policy)
}
controlPanelApi.terminal = async () => clone(terminal)
controlPanelApi.terminalJob = async (): Promise<TerminalJobState> => ({ job: clone(terminal.jobs[0]!), tail: { job_id: "fixture-job", cursor: 0, next_cursor: 0, output: "synthetic output", total_output_bytes: 16, state: "completed", eof: true, output_truncated: false } })
controlPanelApi.analysis = async () => clone(analysis)
const sampleJobs: import("@/shared/api/analysis").QueueJob[] = Array.from({ length: 14 }, (_, i) => ({
  job_id: "00000000-0000-4000-8000-" + String(i).padStart(12, "0"), program: "sample-" + i + ".elf",
  operation: "behavior", state: i === 0 ? "running" : i < 4 ? "accepted" : i === 4 ? "outcome_unknown" : "succeeded",
  created_at_ms: Date.now() - 15000, started_at_ms: i > 0 && i < 4 ? null : Date.now() - 12000,
  updated_at_ms: Date.now() - 2000, worker_index: 0, terminal: i >= 4, cancel_requested: false,
  recovery_required: i === 4, restored: false, error_code: i === 4 ? "outcome_unknown" : null, retryable: false,
}))
controlPanelApi.analysisJobs = async () => {
  if (fixture.queueOffline) throw Error("provider request failed")
  return { jobs: clone(sampleJobs), count: sampleJobs.length, next_offset: null, journal_healthy: true }
}
controlPanelApi.startProjectAnalysis = async (id, job_id, folder, generation) => {
  if (generation !== "confirmed" || !job_id) throw new Error("Unverified job")
  fixture.started.push({id, folder})
  sampleJobs.unshift({ ...sampleJobs[0]!, job_id, program:"", folder, operation:"project_analysis", verified:1, total:3 })
  return { job_id, state:"accepted" }
}
controlPanelApi.cancelAnalysisJob = async id => {
  const item = sampleJobs.find(row => row.job_id === id)
  if (!item || item.terminal) throw new Error("Invalid cancellation")
  Object.assign(item, { cancel_requested: true, terminal: true, state: "cancelled" })
  return {}
}
controlPanelApi.createAnalysisProject = async (name) => {
  fixture.creates++; fixture.lastCreated = name
  if (fixture.deferCreate) await new Promise<void>(resolve => { fixture.releaseCreate = resolve })
  if (fixture.failCreate) throw new Error("Synthetic project refusal")
  const result = { project_id: `fixture-new-${fixture.creates}`, name, group: "fixture", session: "idle", worker_index: -1, path: "/test" }
  ;(analysis.overview.projects as Array<typeof result>).push(result)
  return { ...result }
}
controlPanelApi.analysisProject = async (_,folder="/") => ({ session: { session: "active", session_generation: "confirmed" }, files: { folders: folder === "/" ? ["Boot"] : [] }, programs: [], folder })
controlPanelApi.openAnalysisProject = async id => {
  Object.assign(window, { openedProject: id })
  return {project_id:id}
}
let scans = 0
controlPanelApi.projectStatistics = async (id, scope) => {
  Object.assign(window, { lastStatisticsTree: scope.tree })
  if (fixture.invalidSnapshot) return {project_id:id, modules:[], totals:{}} as never
  const covered = 2 + (++scans % 3)
  const counts = {functions:12, eligible:10, covered, coverage_percent:covered*10, semantic_named:6, named_percent:60, unnamed:4,
    hypothesis:covered-1, strong_hypothesis:1, traced:0, invalid_evidence:0, unclassified:12-covered, entry:1, forwarders:1}
  if (scope.deduplicate) throw new Error("Every program path must be counted")
  const n = 12 - scope.exclude.split("\n").filter(Boolean).length
  const modules = Array.from({length:n}, (_,i) => ({path:"/Boot/program_"+i+".elf",file_id:String(i),modified_ms:Date.now()-i*1000,counts}))
  const totals = { ...counts, programs:n }
  for (const key of Object.keys(counts) as Array<keyof typeof counts>) if (!key.endsWith("percent")) totals[key] *= n
  return {project_id:id, complete:true, snapshot_version:"fixture_version_"+scans,started_ms:Date.now(),observed_ms:Date.now(),totals,
    recent_changes:scans === 2 ? [{path:"/Boot/program_0.elf",observed_ms:modules[0]!.modified_ms,
      changes:[{field:"hypothesis",before:2,after:3}]}] : [],
    modules, selected_programs:n, excluded:[], unavailable:[], completed_copies:{incoming:7, outgoing:2, incomplete:false}}
}
controlPanelApi.setAnalysisWorker = async () => { throw new Error("Worker mutation not allowed by fixture") }
controlPanelApi.deleteAnalysisProject = async () => { throw new Error("Delete not allowed by fixture") }
controlPanelApi.deleteWorkspace = async () => { throw new Error("Delete not allowed by fixture") }
controlPanelApi.deleteTerminalJob = async () => { throw new Error("Delete not allowed by fixture") }
controlPanelApi.cleanupTerminalJobs = async () => { throw new Error("Cleanup not allowed by fixture") }
i18n.global.locale.value = "en"
const view = new URLSearchParams(location.search).get("view")
if (!view || !["terminal", "ghidra", "analyzer", "settings", "workbench"].includes(view)) throw new Error("Explicit view required")
if (new URLSearchParams(location.search).has("recent")) {
  analysis.overview.projects = Array.from({length: 12}, (_, i) => ({
    project_id: "recent-" + i, name: "Recent-" + i, session: i ? "available" : "busy", session_generation: i ? null : "confirmed", repository_identity: "repo-" + i,
    last_used_ms: Date.now() - i * 3600000, path: "/test/recent-" + i, worker_index: i ? null : 0,
  }))
  analysis.overview.workers = [{ worker_index: 0, assignment_token: "first", project_id: "recent-0", state: "active" }]
  const inspect = controlPanelApi.analysisProject
  controlPanelApi.analysisProject = async (id, folder, signal) => {
    if (!fixture.stall) return inspect(id, folder, signal)
    fixture.programReads++
    await new Promise<void>(resolve => signal?.addEventListener("abort", () => {
      fixture.aborted = true
      resolve()
    }, { once: true }))
    return inspect(id, folder)
  }
  let checks = 0
  controlPanelApi.analysisWorkers = async () => ({ workers: [
    ++checks <= 3 ? { worker_index: 0, assignment_token: "live", project_id: "recent-0", state: "active" }
      : { worker_index: 0, assignment_token: "other", project_id: "another-project", state: "active" },
  ], count: 1 })
  controlPanelApi.recoverAnalysisWorker = async (index, token, project, reopen) => {
    fixture.restarts.push(index)
    if (index !== 0 || token !== "live" || project !== "recent-0" || reopen !== true) throw Error("Wrong restart scope")
    return { worker_index: index, previous_project_id: project, recovered: true, reopened: true }
  }
  controlPanelApi.releaseAnalysisProject = async (id, generation) => {
    if (generation !== "confirmed") throw Error("Unexpected session")
    fixture.releases.push(id)
    throw Object.assign(new Error("provider request failed"), {status: 409})
  }
}
if (new URLSearchParams(location.search).has("recovery")) {
  const mock = Object.assign(fixture, { phase: "busy", releaseOpen: () => {}, held: false, failedFolder: false })
  controlPanelApi.openAnalysisProject = async () => {
    mock.held = true
    await new Promise<void>(resolve => { mock.releaseOpen = resolve })
    return {}
  }
  controlPanelApi.analysis = async () => ({ meta:{}, overview:{complete:true,projects:[
    {project_id:"first",name:"First",session:"available"},
    {project_id:"second",name:"Second",session:mock.phase,session_generation:mock.session},
  ]}})
  controlPanelApi.analysisProject = async (_,folder="/",signal) => {
    fixture.programReads++
    if (mock.stall) await new Promise<void>(resolve => signal?.addEventListener("abort", () => {
      fixture.aborted = true
      resolve()
    }, {once:true}))
    return {folder,session:{session:mock.phase,session_generation:mock.session},programs:[],
      files:mock.failedFolder || mock.phase==="busy" ? {} : {folders:["Boot"],files:[{path:"/sample.elf",name:"sample.elf"}]},
      warnings:mock.failedFolder ? ["project_files_unavailable"] : []}
  }
  controlPanelApi.openAnalysisProgram = async () => { mock.stall=true; return {} }
}
const testPrograms = new URLSearchParams(location.search).has("programs")
if (testPrograms) {
  const active = { name:"same.elf", path:"/A/same.elf" }
  const target = { name:"same.elf", path:"/B/same.elf" }
  const programs = [active]
  ;(analysis.overview.projects as Array<Record<string, unknown>>).push({
    project_id:"busy",name:"Busy project",session:"busy",path:"/busy",worker_index:1,
  })
  controlPanelApi.analysisProject = async (_,folder="/") => {
    fixture.programReads++
    return { session:{session:"active",session_generation:"test-session"},
      files:{folders:["Boot"],files:[target]}, folder, programs:fixture.partialPrograms?[]:clone(programs),
      warnings:fixture.partialPrograms?["programs_unavailable"]:[] }
  }
  controlPanelApi.openAnalysisProgram = async (_, path) => {
    if (path !== target.path) throw Error("Unexpected open path")
    programs.push(target)
    return {}
  }
}
if (view === "workbench" || testPrograms) {
  analysisApi.analysisFunctions = async (_, program) => ({file_id: program, session_generation: "test-session", functions: [], next_offset:null})
  analysisApi.inspectAnalysisProgram = async () => ({ functions: [] })
  analysisApi.saveAnalysisProgram = async (_, program, identity) => {
    if (identity.file_id !== program || identity.session_generation !== "test-session") throw Error("Missing save identity")
    fixture.selectedSave = program
    return { queued: true, delay_seconds: 1, path: program, ...identity }
  }
  analysisApi.analysisSaveStatus = async () => {
    fixture.checks++
    return { session: "active", session_generation: fixture.session, autosave_pending: fixture.pending, autosave_status: fixture.pending ? "pending" : "idle" }
  }
}
if (view === "settings") {
  analysis.overview.workers = [
    { worker_index: 0, assignment_token: "first", project_id: "fixture-project", project_name: "Fixture project", state: "active", running: false },
    { worker_index: 1, assignment_token: "second", project_id: "second", project_name: "Analysis", state: "busy", running: true },
  ]
  const autosave_available = !new URLSearchParams(location.search).has("offline")
  let state = { revision: 1, worker_count: 2, autosave_available, idle_timeout_seconds: 900,
    policy: { max_open_projects: 0, autosave_enabled: false, autosave_delay_seconds: 5 } }
  controlPanelApi.analysisPolicy = async () => clone(state)
  controlPanelApi.setAnalysisPolicy = async payload => {
    fixture.saves++
    if (fixture.failSave) throw Object.assign(new Error("Stale settings"), { status: 409 })
    fixture.lastSaved = clone({ ...payload })
    state = { ...clone(payload), revision: state.revision + 1, worker_count: 2, autosave_available }
    return clone(state)
  }
  controlPanelApi.recoverAnalysisWorker = async (index, token, project) => {
    if (token !== "first" || project !== "fixture-project") throw new Error("Unexpected assignment")
    fixture.restarts.push(index)
    return {}
  }
}
if (new URLSearchParams(location.search).has("contents")) {
  const { eventBus } = await import("@/shared/events/bus")
  eventBus.setSessionActive(true)
  const signal = (project_id: string, type = "analysis.project.contents") =>
    eventBus.publishMock("management.events", type, { project_id })
  const mock = Object.assign(fixture, { signal, reads: 0, jobs: 0, currentGeneration: "confirmed" })
  const inspect = controlPanelApi.analysisProject
  const jobs = controlPanelApi.analysisJobs
  controlPanelApi.analysisJobs = async (...args) => { mock.jobs++; return jobs(...args) }
  controlPanelApi.analysisProject = async (...args) => {
    const current = await inspect(...args)
    current.session.session_generation = mock.currentGeneration
    if (++mock.reads === 1) {
      signal(args[0])
      signal(args[0])
    } else if (mock.reads !== 4) return current
    // Omit completion on the fourth read to exercise missed-event recovery.
    return { ...current, files: {}, programs: [], refreshing: true, programs_refreshing: true,
      warnings: ["programs_unavailable", "project_files_unavailable"] }
  }
}
if (new URLSearchParams(location.search).has("workers")) {
  const { settingsApi } = await import("@/shared/api/settings")
  settingsApi.analysisVocabulary = async () => ({ vocabulary: "standard" })
  const { eventBus } = await import("@/shared/events/bus")
  eventBus.setSessionActive(true)
  const mock = Object.assign(fixture, { assignment: "first", emergencies: 0, workerReads: 0,
    advance(assignment: string) {
      mock.assignment = assignment
      eventBus.publishMock("management.events", "analysis.overview.changed", {})
    }
  })
  controlPanelApi.analysisWorkers = async () => {
    mock.workerReads++
    return { count: 2, workers: [
      { worker_index: 0, assignment_token: mock.assignment, project_id: "fixture-project", project_name: "Fixture project", state: mock.assignment === "healthy" ? "idle" : "busy", enabled: true,
        recovery_required: mock.assignment !== "healthy", pending_operation: mock.assignment === "healthy" ? null :
          {kind:"http",operation_id:mock.assignment === "first" ? "current-operation" : "new-operation"} },
      { worker_index: 1, project_id: null, state: "idle" },
    ] }
  }
  controlPanelApi.recoverAnalysisWorker = async (index, token, project) => {
    if (index !== 0 || token !== "first" || project !== "fixture-project") throw Error("Wrong worker")
    fixture.restarts.push(index)
    return { worker_index: index, previous_project_id: project, recovered: true }
  }
  controlPanelApi.emergencyRecoverAnalysisWorker = async (index, token, project, operation) => {
    if (operation !== "current-operation") throw Error("Unexpected native operation")
    if (index !== 0 || token !== "first" || project !== "fixture-project") throw Error("Wrong worker")
    mock.emergencies++
    return { worker_index: index, previous_project_id: project, recovered: false, pending: true }
  }
}
if (new URLSearchParams(location.search).has("editor")) {
  const { editorFixture } = await import("./ghidra-editor.fixture")
  editorFixture(analysis, fixture)
}
if (new URLSearchParams(location.search).has("live")) {
  const { liveStatisticsFixture } = await import("./ghidra-live-statistics.fixture")
  liveStatisticsFixture()
}
const workbench = () => h(GhidraProgramWorkbench, { projectId: "fixture-project", sessionGeneration: "test-session", programs: ["/test.elf"] })
const component = view === "workbench" ? workbench : view === "terminal" ? ServerTerminalPage : view === "settings" ? GhidraSettings : view === "analyzer" ? AnalyzerGPage : GhidraProjects
const { navigation } = await import("@/shared/navigation/router")
const guardTest = new URLSearchParams(location.search).has("navigation")
if (guardTest) {
  navigation.start()
  navigation.navigate("services/ghidra/settings", true)
  navigation.navigate("services/ghidra/projects")
}
const routed = () => h("div", [
  h("button", { onClick: () => navigation.navigate("services/ghidra/settings") }, "Go to settings"),
  navigation.path.value === "services/ghidra/settings" ? h("p", "At settings") : h(component),
])
const app = createApp({ render: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => h("main", { class: "p-3" }, [h(guardTest ? routed : component), h(ConfirmationHost)]) }) })
app.use(i18n)
app.mount("#app")
