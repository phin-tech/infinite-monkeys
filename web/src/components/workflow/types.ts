import type { IssueState, RunOutcome, StepKind } from "../../lib/types";

export interface StepVisualRunState {
  className: string;
  badge: string;
  badgeClass: string;
}

export interface StepMetrics {
  tokens: number;
  cost: number;
  attempts: number;
}

export interface WorkflowStepNodeData extends Record<string, unknown> {
  stepKey: string;
  name: string;
  stepKind: StepKind;
  checkLabel: string;
  subWorkflowLabel: string;
  agentName: string;
  enterState: IssueState | "";
  isEntry: boolean;
  isSelected: boolean;
  readOnly: boolean;
  runState: StepVisualRunState | null;
  metrics: StepMetrics;
  onDoubleClick: (stepKey: string) => void;
}

export interface WorkflowFinishNodeData extends Record<string, unknown> {
  completed: boolean;
  dimmed: boolean;
  readOnly: boolean;
}

export type EdgeColorClass =
  | "default"
  | "active"
  | "approved"
  | "done"
  | "changes_requested"
  | "failed";

export type EdgeLimitClass = "" | "active" | "handoff" | "idle" | "exhausted";

export interface WorkflowEdgeData extends Record<string, unknown> {
  edgeIndex: number;
  primaryText: string;
  onOutcome: RunOutcome;
  setState: IssueState | "";
  colorClass: EdgeColorClass;
  isLoopBack: boolean;
  loopLane: number;
  parallelOffset: number;
  limitLabel: string | null;
  limitClass: EdgeLimitClass;
  traversed: boolean;
  dimmed: boolean;
  readOnly: boolean;
  isSelected: boolean;
  onEditEdge: (edgeIndex: number) => void;
}
