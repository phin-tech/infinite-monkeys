import type { IssueState } from "./types";

const rank: Record<IssueState, number> = {
  in_review: 0,
  in_progress: 1,
  todo: 2,
  backlog: 3,
  done: 4,
  canceled: 5,
};

export function orderIssues<T extends { state: IssueState }>(issues: readonly T[]): T[] {
  return [...issues].sort((a, b) => rank[a.state] - rank[b.state]);
}
