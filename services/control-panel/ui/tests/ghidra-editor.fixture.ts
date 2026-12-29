import { analysisApi, type AnalysisAnnotation, type AnalysisComments, type AnalysisFunction, type AnalysisState } from "@/shared/api/analysis"
import { controlPanelApi } from "@/shared/api/control-panel"

export function editorFixture(state: AnalysisState, fixture: { partialPrograms: boolean }) {
  const session_generation = "test-session"
  const mutation = { autosave: { enabled: false, queued: false, session_generation } }
  const root = "/Boot/BootManager.efi"
  const library = "/Lib/Storage.efi"
  const programs = [root]
  const functions = ["InitializeBootDevices", "ReadBootOrder", "ConnectConsole", "EnumerateVolumes", "LoadBootOption", "OpenDevicePath", "InstallProtocols", "WaitForMedia", "CompareDevicePaths", "UpdateBootMenu", "SelectDefaultEntry", "FUN_00401840", "FUN_00401c90", "ParseLoadOptions", "GetVolumeLabel", "ExitBootServices"]
    .map((name, i) => ({ name, address: "ram:" + (0x401000 + i * 0x80).toString(16).padStart(8, "0") }))
  const ext = { name: "OpenVolume", address: "ram:00602000" }
  const code = [
    "EFI_STATUS InitializeBootDevices(BOOT_CONTEXT *ctx)", "{",
    "    EFI_STATUS status;", "    uint32_t count = 0;", "    EFI_HANDLE volume;", "",
    "    if (ctx == NULL) {", "        return EFI_INVALID_PARAMETER;", "    }", "",
    "    /* Read the saved boot order from NVRAM. */",
    "    status = ReadBootOrder(ctx, &count);", "    if (status != EFI_SUCCESS) {", "        return status;", "    }", "",
    "    for (uint32_t i = 0; i < count; ++i) {",
    "        volume = OpenVolume(ctx->devices[i]);", "        if (volume == NULL) {", "            continue;", "        }",
    '        LogEvent("Volume ready", i);', "        ctx->active = volume;", "        return EFI_SUCCESS;", "    }", "",
    "    return EFI_NOT_FOUND;", "}",
  ]
  const all = (p: string) => p === library ? [ext] : functions
  const get = (p: string, a: string) => all(p).find(row => row.address === a)!
  const comments = new Map<string, AnalysisComments>()
  const annotations = new Map<string, AnalysisAnnotation>()
  ;(state.overview.projects as Array<{name: string}>)[0].name = "UEFI · Sample firmware"
  controlPanelApi.analysisProject = async (_,folder="/") => ({
    session: { session:test.uncertain ? "uncertain" : "active", session_generation }, programs: fixture.partialPrograms || test.uncertain ? [] : [...programs], folder,
    warnings: fixture.partialPrograms ? ["programs_unavailable"] : [],
    files: { folders: folder === "/" ? ["Boot","Drivers","Lib","Platform","Samples"] : [], files: folder === "/" ? [] : (folder === "/Lib" ? [library] : [root, "/Boot/Console.efi", "/Boot/BootPolicy.efi", "/Boot/DevicePath.efi"]).map(path => ({ name:path.split("/").pop(), path })) },
  })
  controlPanelApi.openAnalysisProgram = async (_, path) => {
    if (!path.startsWith("/Boot/") && path !== library) throw Error("Unexpected module")
    if (!programs.includes(path)) programs.push(path)
    return {}
  }
  analysisApi.analysisFunctions = async (_, program, query) => ({
    session_generation, file_id:program, functions: new URLSearchParams(location.search).has("unanalysed") ? [] : all(program).filter(row => (row.name + row.address).toLowerCase().includes(query.toLowerCase())), next_offset: null,
  })
  analysisApi.analysisFunction = async (_, program, address, _signal, expected) => {
    if (expected && expected !== program) throw Error("Program was replaced")
    const row = get(program, address)
    if (!row || row.name === "ConnectConsole") throw Error("No pseudo-C here")
    const first = row.address === functions[0].address
    const calls: AnalysisFunction["calls"] = [
      { name:"ReadBootOrder", address:functions[1].address, kind:"internal", site:"ram:00401021", line:12, program },
      { name:programs.includes(library) ? "VolumeExport" : "OpenVolume", import_name:"OpenVolume", kind:"external", site:"ram:00401043", library:"Storage", line:18, program:library, ...(programs.includes(library) ? {address:ext.address} : {reason:"program_closed"}) },
      { name:"LogEvent", kind:"external", site:"ram:00401066", library:"Diagnostics", line:22, reason:"library_unmapped" },
    ]
    for (const call of calls) {
      call.file_id = call.program
      call.start = code[call.line! - 1].indexOf(call.import_name ?? call.name)
      call.end = call.start + (call.import_name ?? call.name).length
    }
    return {
      program, address, name:row.name, file_id:program, session_generation, signature:first ? code[0] : "int " + row.name + "(void)",
      pseudocode:first ? code.join("\n") : "int " + row.name + "(void)\n{\n    return 0;\n}",
      calls:first ? calls : [], callers:program === library ? [] : [{kind:"internal", program, file_id:program, ...(first ? functions[2] : functions[0]), site:"ram:00401052"}],
      calls_truncated:false, callers_truncated:false,
    }
  }
  analysisApi.analysisFunctionMetadata = async (_, program, address) => {
    if (get(program,address)?.name !== "ConnectConsole") throw Error("Unknown function")
    return { session_generation, file_id:program, program, address, name:"ConnectConsole", signature:"void ConnectConsole(void)" }
  }
  analysisApi.analysisComments = async (_, program, address) => comments.get(program + address) ?? {
    program, file_id:program, address, plate:null, eol:null, pre:"Check media availability before selecting an entry.", post:null, repeatable:null,
  }
  analysisApi.setAnalysisComment = async (id, program, input) => {
    const before = await analysisApi.analysisComments(id, program, input.address)
    if ((before[input.type] ?? "") !== input.previous) throw Error("Concurrent edit")
    if (input.session_generation !== session_generation) throw Error("Missing session")
    comments.set(program + input.address, { ...before, [input.type]: input.comment })
    return mutation
  }
  analysisApi.analysisAnnotation = async (_, program, address) => annotations.get(program + address) ?? {
    file_id:program, revision:"initial", raw_name:get(program,address).name, name:get(program,address).name,
    confidence:"strong_hypothesis", managed:true, verified_runtime_trace:false,
    description:"Reads the boot order, then opens the first available volume.",
    evidence:{kind:"static", reference:"ReadBootOrder at ram:00401021"},
  }
  analysisApi.annotateFunction = async (id, program, input) => {
    const before = await analysisApi.analysisAnnotation(id,program,input.address)
    const row = get(program,input.address)
    row.name = input.name
    annotations.set(program + input.address, {...before,...input,raw_name:row.name})
    return mutation
  }
  analysisApi.inspectAnalysisProgram = async () => ({parameters:[{name:"ctx",type:"BOOT_CONTEXT *"}],locals:[{ name:"status",type:"EFI_STATUS" }]})
  analysisApi.renameAnalysisVariable = async () => { throw Error("Variable changed") }
  const test = Object.assign(fixture, { uncertain: false, label: "", staleSave: false, releasing: false, releaseFailed: false })
  controlPanelApi.releaseAnalysisProject = async () => {
    test.releasing = true
    for (let i=0; i<500 && !test.releaseFailed; i++) await new Promise(resolve => setTimeout(resolve, 20))
    throw Error("Release interrupted")
  }
  analysisApi.createAnalysisLabel = async (_, program, address, name, identity) => {
    if (identity.file_id !== program || identity.session_generation !== session_generation) throw Error("Missing label identity")
    test.label = address + ":" + name
    return mutation
  }
  analysisApi.setAnalysisPrototype = async (_, program, _address, _new, old, identity) => {
    if (identity.file_id !== program || identity.session_generation !== session_generation || old !== "void ConnectConsole(void)") throw Error("Missing guard")
    throw Error("Prototype conflict")
  }
  analysisApi.setAnalysisVariableType = async (_, program, _address, name, _new, old, identity) => {
    if (identity.file_id !== program || identity.session_generation !== session_generation || name !== "status" || old !== "EFI_STATUS") throw Error("Missing guard")
    throw Error("Type conflict")
  }
  analysisApi.saveAnalysisProgram = async (_, program, identity) => {
    if (identity.file_id !== program || identity.session_generation !== session_generation) throw Error("Missing save identity")
    return { success: true, ...identity, path: program, session_generation: test.staleSave ? "other" : session_generation }
  }
}
