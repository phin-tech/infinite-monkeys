export type TabId = "plans" | "schedules" | "workflows" | "worker" | "settings";

export interface RouteState {
  tab: TabId;
  projectId: string | null;
  issueId: string | null;
  workflowId: string | null;
  workflowRunId: string | null;
}

const EMPTY_ROUTE: RouteState = {
  tab: "plans",
  projectId: null,
  issueId: null,
  workflowId: null,
  workflowRunId: null,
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
  const [section, first, second] = segments;

  if (section === "plans") {
    return {
      tab: "plans",
      projectId: first ?? null,
      issueId: second ?? null,
      workflowId: null,
      workflowRunId: null,
    };
  }
  if (section === "issues" && first) {
    return {
      tab: "plans",
      projectId: null,
      issueId: first,
      workflowId: null,
      workflowRunId: null,
    };
  }
  if (section === "schedules") {
    return {
      tab: "schedules",
      projectId: null,
      issueId: null,
      workflowId: null,
      workflowRunId: null,
    };
  }
  if (section === "workflows") {
    return {
      tab: "workflows",
      projectId: null,
      issueId: null,
      workflowId: first ?? null,
      workflowRunId: null,
    };
  }
  if (section === "runs" && first) {
    return {
      tab: "workflows",
      projectId: null,
      issueId: null,
      workflowId: null,
      workflowRunId: first,
    };
  }
  if (section === "worker") {
    return {
      tab: "worker",
      projectId: null,
      issueId: null,
      workflowId: null,
      workflowRunId: null,
    };
  }
  if (section === "settings") {
    return {
      tab: "settings",
      projectId: null,
      issueId: null,
      workflowId: null,
      workflowRunId: null,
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
    case "workflows":
      if (state.workflowRunId) {
        return `/app/runs/${encodeURIComponent(state.workflowRunId)}`;
      }
      if (state.workflowId) {
        return `/app/workflows/${encodeURIComponent(state.workflowId)}`;
      }
      return "/app/workflows";
    case "plans":
      if (state.projectId && state.issueId) {
        return `/app/plans/${encodeURIComponent(state.projectId)}/${encodeURIComponent(state.issueId)}`;
      }
      if (state.projectId) {
        return `/app/plans/${encodeURIComponent(state.projectId)}`;
      }
      if (state.issueId) {
        return `/app/issues/${encodeURIComponent(state.issueId)}`;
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
