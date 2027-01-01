export type TabId =
  | "plans"
  | "schedules"
  | "workflows"
  | "runs"
  | "worker"
  | "settings";

export interface RouteState {
  tab: TabId;
  projectId: string | null;
  workflowId: string | null;
  workflowRunId: string | null;
  runId?: string | null;
}

const EMPTY_ROUTE: RouteState = {
  tab: "plans",
  projectId: null,
  workflowId: null,
  workflowRunId: null,
  runId: null,
};

function decodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

export function parseRoute(pathname: string): RouteState {
  const clean = pathname.replace(/\/+$/, "") || "/";
  if (clean === "/" || clean === "/app") {
    return { ...EMPTY_ROUTE };
  }
  const rest = clean.startsWith("/app/") ? clean.slice(5) : null;
  if (!rest) {
    return { ...EMPTY_ROUTE };
  }
  const segments = rest.split("/").filter(Boolean).map(decodeSegment);
  const [section, first] = segments;

  if (section === "plans") {
    return {
      tab: "plans",
      projectId: first ?? null,
      workflowId: null,
      workflowRunId: null,
      runId: null,
    };
  }
  if (section === "schedules") {
    return {
      tab: "schedules",
      projectId: null,
      workflowId: null,
      workflowRunId: null,
      runId: null,
    };
  }
  if (section === "workflows") {
    return {
      tab: "workflows",
      projectId: null,
      workflowId: first ?? null,
      workflowRunId: null,
      runId: null,
    };
  }
  if (section === "runs") {
    if (first && first.startsWith("WFR-")) {
      return {
        tab: "workflows",
        projectId: null,
        workflowId: null,
        workflowRunId: first,
        runId: null,
      };
    }
    return {
      tab: "runs",
      projectId: null,
      workflowId: null,
      workflowRunId: null,
      runId: first ?? null,
    };
  }
  if (section === "worker") {
    return {
      tab: "worker",
      projectId: null,
      workflowId: null,
      workflowRunId: null,
      runId: null,
    };
  }
  if (section === "settings") {
    return {
      tab: "settings",
      projectId: null,
      workflowId: null,
      workflowRunId: null,
      runId: null,
    };
  }
  return { ...EMPTY_ROUTE };
}

export function routePath(state: RouteState): string {
  switch (state.tab) {
    case "schedules":
      return "/app/schedules";
    case "worker":
      return "/app/worker";
    case "settings":
      return "/app/settings";
    case "runs":
      if (state.runId) {
        return `/app/runs/${encodeURIComponent(state.runId)}`;
      }
      return "/app/runs";
    case "workflows":
      if (state.workflowRunId) {
        return `/app/runs/${encodeURIComponent(state.workflowRunId)}`;
      }
      if (state.workflowId) {
        return `/app/workflows/${encodeURIComponent(state.workflowId)}`;
      }
      return "/app/workflows";
    case "plans":
      if (state.projectId) {
        return `/app/plans/${encodeURIComponent(state.projectId)}`;
      }
      return "/app/plans";
  }
}

export function routeUrl(state: RouteState): string {
  const path = routePath(state);
  if (typeof window === "undefined") return path;
  return `${window.location.origin}${path}`;
}

export function navigate(state: RouteState, replace = false): void {
  if (typeof window === "undefined") return;
  const target = routePath(state);
  if (window.location.pathname === target) return;
  try {
    if (replace) {
      window.history.replaceState(null, "", target);
    } else {
      window.history.pushState(null, "", target);
    }
  } catch {
    // Ignore History API errors in restricted contexts (e.g. sandboxed WebViews).
  }
}
