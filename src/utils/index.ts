// 🚪 ПУБЛИЧНЫЙ КОНТРАКТ утилит
export { renderMarkdown } from './markdown'
export { formatDuration } from './duration'
export { stripStreamArtifacts, extractChannelThought, visibleStreamText } from './stream-filter'
export { buildChatPage, buildWebviewPage } from './chat-dom'
export type { ChatPageElements, SharedChatControls } from './chat-dom'
export { buildSessionMarkdown, copyMarkdownToClipboard, sessionMarkdownFileName } from './session-clipboard'
export type { SessionCopyDelivery } from './session-clipboard'

// Generic-механика custom JSON-фенсов (имена подаёт реестр схем, ui-слой):
// контракт SchemeRenderer — форма рендера агентов.
export {
  registerCustomJsonFence,
  customJsonFenceTypes,
} from './custom-fences'
export type { SchemeMode, SchemeRenderer } from './custom-fences'

// Константа и заполнители селектов моделей/агентов перенесены в
// ./model-options (чтобы не тянуть store в leaf-утилиту), ре-экспортируются
// отсюда для обратной совместимости.
export {
  CLOUD_ROUTER_PREFIXES,
  isCloudModelPath,
  fillModelSelect,
  syncModelSelectTitle,
  fillAgentSelect,
  renderCloudRouterOptions,
  getAgentDisplayName,
} from './model-options'

// Единственный источник правды о видимости entry points.
export {
  isAgentVisible,
  isGraphAgent,
  hasFusableGroups,
  findAgentEntry,
  visibleAgentEntries,
  agentOptionLabel,
  getSelectedAgentName,
  resolveVisibilityAgainstCatalog,
} from './agent-visibility'

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${Math.round(bytes)} B`;
}

export function formatSpeed(bps?: number): string {
  if (bps == null || !isFinite(bps) || bps < 0) return "0 B/s";
  if (bps === 0) return "0 B/s";
  return `${formatBytes(bps)}/s`;
}