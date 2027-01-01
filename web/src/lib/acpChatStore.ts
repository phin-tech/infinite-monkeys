export interface PersistedChatEntry {
  id: string;
  role: "user" | "agent" | "tool" | "permission" | "error";
  text: string;
  toolName?: string;
  toolStatus?: string;
  resolved?: boolean;
  images?: Array<{ name: string }>;
}

export interface PersistedAcpChatState {
  selectedProfileId: string;
  promptDraft: string;
  entries: PersistedChatEntry[];
  submittedQuestionIds: Record<string, boolean>;
}

const STORAGE_PREFIX = "imk-acp-chat:v1:";
const MAX_STORED_ENTRIES = 200;

// In-memory seq tracker so switching tabs within the same app session doesn't
// replay already-rendered ACP events from the running backend process.
const lastSeqByProject = new Map<string, number>();

export function getLastSeqForProject(projectId: string): number {
  return lastSeqByProject.get(projectId) ?? 0;
}

export function setLastSeqForProject(projectId: string, seq: number): void {
  lastSeqByProject.set(projectId, seq);
}

export function loadAcpChatState(projectId: string): PersistedAcpChatState | null {
  try {
    const raw = localStorage.getItem(`${STORAGE_PREFIX}${projectId}`);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<PersistedAcpChatState>;
    return {
      selectedProfileId:
        typeof parsed.selectedProfileId === "string" ? parsed.selectedProfileId : "",
      promptDraft: typeof parsed.promptDraft === "string" ? parsed.promptDraft : "",
      entries: Array.isArray(parsed.entries) ? parsed.entries : [],
      submittedQuestionIds:
        parsed.submittedQuestionIds && typeof parsed.submittedQuestionIds === "object"
          ? parsed.submittedQuestionIds
          : {},
    };
  } catch {
    return null;
  }
}

export function saveAcpChatState(
  projectId: string,
  state: PersistedAcpChatState,
): void {
  try {
    const trimmedEntries = state.entries
      .slice(-MAX_STORED_ENTRIES)
      .map((e) => ({
        id: e.id,
        role: e.role,
        text: e.text,
        ...(e.toolName !== undefined ? { toolName: e.toolName } : {}),
        ...(e.toolStatus !== undefined ? { toolStatus: e.toolStatus } : {}),
        ...(e.resolved !== undefined ? { resolved: e.resolved } : {}),
        ...(e.images && e.images.length > 0
          ? { images: e.images.map((img) => ({ name: img.name })) }
          : {}),
      }));
    const payload: PersistedAcpChatState = {
      selectedProfileId: state.selectedProfileId,
      promptDraft: state.promptDraft,
      entries: trimmedEntries,
      submittedQuestionIds: state.submittedQuestionIds,
    };
    localStorage.setItem(`${STORAGE_PREFIX}${projectId}`, JSON.stringify(payload));
  } catch {
    // Ignore storage quota / privacy errors.
  }
}

export function clearAcpChatState(projectId: string): void {
  lastSeqByProject.delete(projectId);
  try {
    localStorage.removeItem(`${STORAGE_PREFIX}${projectId}`);
  } catch {
    // Ignore storage errors.
  }
}
