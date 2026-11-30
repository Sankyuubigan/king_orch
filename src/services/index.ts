// 🚪 ПУБЛИЧНЫЙ КОНТРАКТ сервисного слоя
export { saveSession, loadSession, fetchSessions, deleteSession, renameSession, openSessionFolder } from './SessionService'
export { countTokens } from './TokenizerService'
export {
  loadMachineCapabilities, machineCapabilities,
  isCapabilityAvailable, capabilityHint,
  setMachineCapabilitiesForTests,
} from './MachineCapabilities'
export type { MachineCapabilitiesSnapshot, MachineCapabilityEntry } from './MachineCapabilities'
export { initPlatformMarker, isMobilePlatform } from './PlatformInfo'
export { readWorkflowFile, saveWorkflow } from './GraphService'
export type {
  WorkflowGraphDef, WorkflowGraphReadResult, GraphDiagnostic, GraphNodeDef, GraphEdgeDef,
  GraphGroupDef, GraphFusedKeyDef,
} from './GraphService'