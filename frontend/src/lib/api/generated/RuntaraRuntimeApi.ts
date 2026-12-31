/* eslint-disable */
/* tslint:disable */
// @ts-nocheck
/*
 * ---------------------------------------------------------------
 * ## THIS FILE WAS GENERATED VIA SWAGGER-TYPESCRIPT-API        ##
 * ##                                                           ##
 * ## AUTHOR: acacode                                           ##
 * ## SOURCE: https://github.com/acacode/swagger-typescript-api ##
 * ---------------------------------------------------------------
 */

/** The verdict of a check. */
export type Verdict = "pass" | "warn" | "decision" | "fail" | "refused";

/**
 * Type hints for reference values.
 * Used to interpret data from unknown sources (e.g., HTTP responses).
 *
 * Note: Type names are aligned with VariableType for consistency:
 * - `integer` for whole numbers
 * - `number` for floating point
 * - `boolean` for true/false
 * - `json` for pass-through JSON (distinct from `object`/`array` in VariableType)
 *
 * Coercion policy: `string`/`boolean` are total (any value has a
 * representation), and `json`/`file` pass through untouched. `integer`/`number`
 * are partial — `null` stays `null`, but a present value that cannot be parsed
 * as the requested type fails the step rather than silently coercing to `0`.
 * The reference's `default` (see [`ReferenceValue`]) supplies an explicit
 * fallback for such values.
 */
export type ValueType =
  | "string"
  | "integer"
  | "number"
  | "boolean"
  | "object"
  | "array"
  | "json"
  | "file";

/** Where a bulk upgrade stands. */
export type UpgradeJobState = "pending" | "running" | "done" | "cancelled";

/** What a dry run does with an effect no mock answers. */
export type Unmocked = "error" | "synthesize" | "real";

/** Trigger type for invocation triggers */
export type TriggerType = "HTTP" | "CRON" | "EMAIL" | "APPLICATION";

export type Tone = "ok" | "waiting" | "failed" | "running" | "muted";

/** What a test found. */
export type TestResult = "ok" | "refused" | "unreachable" | "failed";

/** Termination type providing context for why an execution terminated */
export type TerminationType =
  | "normal_completion"
  | "user_initiated"
  | "queue_timeout"
  | "execution_timeout"
  | "system_error"
  | "label_refused";

/** Why a `suspended` execution is not running. */
export type SuspensionReason =
  | "paused"
  | "waiting_signal"
  | "waiting_instances"
  | "sleeping"
  | "shutdown";

export type Structure = "team" | "region" | "team_region" | "client" | "clean";

export type StartType = "request" | "schedule" | "email" | "app" | "workflow";

export type StartSource = "app" | "email" | "schedule" | "request";

export type SkippedReason = "member" | "invited" | "invalid";

/**
 * Data types for schema fields.
 * Used in input/output schema definitions.
 */
export type SchemaFieldType =
  | "string"
  | "integer"
  | "number"
  | "boolean"
  | "array"
  | "object"
  | "file"
  | "connection";

/**
 * A run's display status: the engine's status (`running`, `suspended`, `completed`,
 * `failed`, `cancelled`), with `paused`, `retrying` and `sample` telling apart runs
 * the engine counts as one of those.
 */
export type RunStatus =
  | "running"
  | "paused"
  | "suspended"
  | "failed"
  | "completed"
  | "cancelled"
  | "retrying"
  | "sample";

/** Non-status predicates for status totals. Counts deliberately ignore pagination. */
export type RunRange = "today" | "yesterday" | "7d" | "custom";

/** How one replay ended. */
export type ReplayEnd =
  | "parked"
  | "inFlight"
  | "stopped"
  | "completed"
  | "failed";

/** Rate limit event types */
export type RateLimitEventType = "request" | "rate_limited" | "retry";

export type OperationDisplayKind =
  | "text"
  | "number"
  | "date"
  | "datetime"
  | "relative";

/**
 * What a run of an older version does when the workflow's runs are moved
 * onto a newer one and a step the newer version adds needs a decision
 * (`:on-upgrade`): a step with side effects the run never made.
 */
export type OnUpgrade = "skip" | "run" | "pin";

/** Memory allocation tier for workflow execution */
export type MemoryTier = "S" | "M" | "L" | "XL";

export type MemberRole = "owner" | "admin" | "member" | "viewer";

export type InstanceCommandEffect =
  | "requested"
  | "applied"
  | "unchanged"
  | "already_terminal";

/** Stable machine-readable reasons for managed submission failures. */
export type InputSubmissionCode =
  | "INPUT_NOT_FOUND"
  | "INPUT_INVALID_REQUEST"
  | "INPUT_INVALID_PAYLOAD"
  | "INPUT_INACTIVE"
  | "INPUT_ALREADY_ANSWERED"
  | "INPUT_OPERATION_CONFLICT"
  | "INPUT_UNAVAILABLE";

export type HelpArea =
  | "orders"
  | "documents"
  | "reconciliation"
  | "approvals"
  | "support"
  | "other";

export type GettingStartedKey =
  | "first_workflow"
  | "decide_next"
  | "ai_tool"
  | "invite";

export type GettingStartedItemState = "open" | "done" | "locked";

export type FieldAccessMode = "read_write" | "read" | "write";

/** Execution status representing the current state of a workflow execution */
export type ExecutionStatus =
  | "queued"
  | "compiling"
  | "running"
  | "suspended"
  | "completed"
  | "failed"
  | "timeout"
  | "cancelled";

/**
 * Where a live execution stands, finer than its `status`: whether it holds
 * execution resources and what resumes it.
 */
export type ExecutionPhase =
  | "running"
  | "waiting_in_process"
  | "suspended"
  | "paused"
  | "waiting_for_label";

/** What may be decided for a step that needs a decision. */
export type DecisionChoice = "run" | "skip" | "map" | "stay";

export type ControlKind =
  | "text"
  | "textarea"
  | "secret_textarea"
  | "password"
  | "number"
  | "toggle"
  | "select"
  | "multi_select"
  | "radio"
  | "date"
  | "datetime"
  | "date_range"
  | "number_range"
  | "tags"
  | "key_value"
  | "lookup"
  | "file";

export type ConnectionStatus =
  | "UNKNOWN"
  | "ACTIVE"
  | "REQUIRES_RECONNECTION"
  | "INVALID_CREDENTIALS"
  | "PENDING_CONFIRMATION";

/**
 * Canonical list of connection categories.
 *
 * Used for grouping connection types in the UI and API responses.
 * When adding a new integration, pick the most specific category that fits.
 */
export type ConnectionCategory =
  | "ecommerce"
  | "file_storage"
  | "llm"
  | "crm"
  | "erp"
  | "database"
  | "email"
  | "messaging"
  | "payment"
  | "cloud"
  | "api";

/**
 * Canonical list of authentication / credential types for connections.
 *
 * Describes **what credentials** are used to authenticate, not how they are
 * transported (e.g. bearer header is a delivery mechanism, not a credential type).
 */
export type ConnectionAuthType =
  | "api_key"
  | "oauth2_authorization_code"
  | "oauth2_client_credentials"
  | "username_password"
  | "ssh_key"
  | "access_key"
  | "connection_string"
  | "custom";

/** Condition expression operators */
export type ConditionOperator =
  | "AND"
  | "OR"
  | "NOT"
  | "GT"
  | "GTE"
  | "LT"
  | "LTE"
  | "EQ"
  | "NE"
  | "STARTS_WITH"
  | "ENDS_WITH"
  | "CONTAINS"
  | "IN"
  | "NOT_IN"
  | "LENGTH"
  | "IS_DEFINED"
  | "IS_EMPTY"
  | "IS_NOT_EMPTY";

export type AiToolStatus = "none" | "waiting" | "connected";

export type AiTool =
  | "claude"
  | "chatgpt"
  | "grok"
  | "mistral"
  | "gemini"
  | "other";

/**
 * The engine actually used for a given call. Only one exists: a runner;
 * kept as an enum so the surfaces and telemetry stay stable.
 */
export type ActiveEngine = "executor";

/** Behavior when `WaitForSignalStep.timeoutMs` elapses without a response. */
export type ActionTimeoutBehavior = "fail" | "remind";

export interface AcceptInvitationRequest {
  token: string;
}

export interface AcceptedInvitation {
  role: MemberRole;
  /** The space the invitation said they work in: where they start. */
  spaceId?: string | null;
  tenant: string;
}

/** A page of one agent's capability summaries. */
export interface AgentCapabilitiesPage {
  /**
   * An agent as the catalog's listing and search answer it: what it is, what
   * connections it takes, how many capabilities it has. No capability's schema.
   */
  agent: CatalogAgentSummary;
  capabilities: CapabilitySummary[];
  /** Pass as `cursor` for the next page; `null` on the last. */
  nextCursor?: string | null;
}

/** API-compatible agent info */
export interface AgentInfo {
  capabilities: CapabilityInfo[];
  description: string;
  hasSideEffects: boolean;
  id: string;
  integrationIds: string[];
  name: string;
  supportsConnections: boolean;
}

/**
 * Simplified agent info without capabilities (for list endpoint).
 *
 * Includes `integrationIds` and `supportsConnections` so callers (and MCP
 * agents) can identify which agents need a connection without an extra
 * `get_agent` round-trip per agent.
 */
export interface AgentSummary {
  /**
   * True for every agent: each is a WebAssembly component, run on a
   * runner. Kept so the surface stays stable.
   */
  componentBacked: boolean;
  description: string;
  id: string;
  /**
   * Connection types this agent can use (e.g. "http_bearer",
   * "openai_api_key"). Pass any of these to `list_connections` as the
   * `integration_id` filter to find usable connections.
   */
  integrationIds: string[];
  name: string;
  supportsConnections: boolean;
}

/** A page of agent summaries. */
export interface AgentsPage {
  agents: CatalogAgentSummary[];
  /** Pass as `cursor` for the next page; `null` on the last. */
  nextCursor?: string | null;
}

export interface AiToolState {
  connectedAt?: string | null;
  mcpAddress: string;
  status: AiToolStatus;
  tool?: null | AiTool;
}

/** Response for `GET /api/runtime/spaces/{spaceId}/ai-usage`. */
export interface AiUsageRollupResponse {
  byModel: ModelUsageBreakdownDto[];
  byWorkflow: WorkflowUsageBreakdownDto[];
  cut?: string | null;
  since: string;
  spaceId: string;
  /** Aggregated AI token and cost totals. */
  totals: TokenUsageTotalsDto;
  until: string;
}

export interface AnswerManyItemDto {
  decisionId: string;
  value: any;
}

export interface AnswerManyResultDto {
  alreadyAnswered: DecisionDto[];
  answered: DecisionDto[];
  invalid: BatchInvalidItemDto[];
}

/** API key record (key_hash is never exposed via serde skip) */
export interface ApiKey {
  created_at: string;
  created_by?: string | null;
  expires_at?: string | null;
  /** @format uuid */
  id: string;
  is_revoked: boolean;
  /**
   * Auth0 `sub` of the user who owns the key. The key acts as this user: it inherits their
   * current role from the tenant Valkey at validation time, and only they may read/revoke it.
   * Required — every key has an owner (enforced by the NOT NULL column).
   */
  issuing_user_id: string;
  /**
   * Token identity — the `token:revoked:{jti}` revocation-denylist key. `None` for
   * legacy rows.
   */
  jti?: string | null;
  key_prefix: string;
  last_used_at?: string | null;
  name: string;
  org_id: string;
  /**
   * Optional narrowing of the inherited role (`read_only`). `None` — the value every key
   * created before scopes existed carries — means no narrowing. Never widens: the role gate
   * still runs on top. See [`ApiKeyScope`].
   */
  scope?: string | null;
}

/** How much of the issuing user's role the key may exercise. Omitted or `full` means no narrowing; `read_only` is every read permission; an array of permission wire-names (e.g. ["workflow:read","workflow:execute"]) is an explicit least-privilege set. */
export type ApiKeyScope =
  | "full"
  | "read_only"
  | (
      | "workflow:read"
      | "workflow:create"
      | "workflow:update"
      | "workflow:delete"
      | "workflow:execute"
      | "workflow:folder_rename"
      | "invocation_history:read"
      | "invocation_history:delete"
      | "database:read"
      | "database:create"
      | "database:update"
      | "database:delete"
      | "trigger:read"
      | "trigger:create"
      | "trigger:update"
      | "trigger:delete"
      | "connection:read"
      | "connection:create"
      | "connection:update"
      | "connection:delete"
      | "analytics:read"
      | "user_management:access"
    )[];

/** Generic API response wrapper */
export interface ApiResponseAiToolState {
  data: {
    connectedAt?: string | null;
    mcpAddress: string;
    status: AiToolStatus;
    tool?: null | AiTool;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseAiUsageRollupResponse {
  /** Response for `GET /api/runtime/spaces/{spaceId}/ai-usage`. */
  data: {
    byModel: ModelUsageBreakdownDto[];
    byWorkflow: WorkflowUsageBreakdownDto[];
    cut?: string | null;
    since: string;
    spaceId: string;
    /** Aggregated AI token and cost totals. */
    totals: TokenUsageTotalsDto;
    until: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseAnswerManyResultDto {
  data: {
    alreadyAnswered: DecisionDto[];
    answered: DecisionDto[];
    invalid: BatchInvalidItemDto[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseBatchCreateSpacesResponse {
  data: {
    refs: Partial<Record<string, string>>;
    spaces: Space[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseConnectionTestResult {
  /** The answer of `POST /connections/{id}/test` and `POST /connections/test`. */
  data: {
    /** @format date-time */
    checkedAt: string;
    /**
     * @format int64
     * @min 0
     */
    durationMs: number;
    /** One plain sentence to show: no secret, nothing of the provider's body. */
    message: string;
    /**
     * The HTTP status the provider answered with, where it answered.
     * @format int32
     * @min 0
     */
    providerStatus?: number | null;
    /** What a test found. */
    result: TestResult;
    /**
     * The connection's status after the test; absent for a connection not
     * saved yet.
     */
    status?: string | null;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseCreateInvocationTriggerResult {
  /** Response payload inside `ApiResponse` for `POST /api/runtime/triggers`. */
  data: InvocationTrigger | PendingStart;
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseCreateOrganisationResponse {
  data: {
    dimensions: Dimension[];
    spaces: Space[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseDecisionDto {
  data: {
    answer: DecisionAnswerDto;
    answered?: null | DecisionAnsweredDto;
    /** @format date-time */
    askedAt: string;
    assignee?: null | DecisionAssigneeDto;
    bulk: boolean;
    /**
     * Why a `closed` decision can no longer be answered: `expired`,
     * `abandoned` or `instance_terminated`. Absent unless closed.
     */
    closureReason?: string | null;
    deadline?: null | DecisionDeadlineDto;
    factValues: Partial<Record<string, any>>;
    facts: DecisionFactDto[];
    id: string;
    question: string;
    questionKey: string;
    requestId: string;
    runId: string;
    /** The run's label, which with the correlation facts says which record this is about. */
    runLabel?: string | null;
    spaceId: string;
    spacePath: string;
    status: string;
    warning?: string | null;
    why?: string | null;
    workflowId: string;
    workflowName: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseDimension {
  data: {
    id: string;
    key: string;
    name: string;
    noneLabel: string;
    noun: string;
    /** @format int32 */
    position: number;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseGettingStarted {
  data: {
    dismissed: boolean;
    items: GettingStartedItem[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseGroupsResponse {
  data: {
    dimension: Dimension;
    rows: GroupRow[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseInstanceCommandOutcomeDto {
  data: {
    outcome: InstanceCommandEffect;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseInvocationTrigger {
  /** Invocation trigger model */
  data: {
    /**
     * Whether the trigger is currently active
     * @example true
     */
    active: boolean;
    /**
     * Where a request start is sent (HTTP triggers only): an absolute URL on
     * the API's public origin. Derived when the trigger is answered, never
     * stored.
     */
    address?: string | null;
    app?: string | null;
    /** Trigger-specific configuration in JSON format */
    configuration?: object | null;
    /**
     * Timestamp when the trigger was created
     * @example "2025-01-15T10:30:00Z"
     */
    created_at: string;
    /** User ID of the caller who created this trigger (for `Own`-scoped authorization). */
    created_by?: string | null;
    /**
     * Unique identifier for the invocation trigger (auto-generated)
     * @example "550e8400-e29b-41d4-a716-446655440000"
     */
    id: string;
    /**
     * Timestamp of the last trigger execution (system-managed)
     * @example "2025-01-15T12:00:00Z"
     */
    last_run?: string | null;
    name?: string | null;
    received_via?: string | null;
    /**
     * Remote tenant identifier for external system triggers
     * @example "remote-tenant-789"
     */
    remote_tenant_id?: string | null;
    sample_payload?: object | null;
    sample_status?: string | null;
    /**
     * Whether only a single instance of this trigger should run at a time
     * @example false
     */
    single_instance: boolean;
    space_id?: string | null;
    start_source?: string | null;
    suggestion_id?: string | null;
    tags?: string[];
    /**
     * Tenant identifier for multi-tenancy support
     * @example "tenant-123"
     */
    tenant_id?: string | null;
    /** Type of trigger */
    trigger_type: TriggerType;
    /**
     * Timestamp when the trigger was last updated
     * @example "2025-01-15T10:30:00Z"
     */
    updated_at: string;
    /**
     * Reference to the workflow to be invoked (`None` for pending start triggers).
     * @example "workflow-456"
     */
    workflow_id?: string | null;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseOperationRequestPage {
  data: {
    content: OperationRequest[];
    first: boolean;
    last: boolean;
    /** @format int32 */
    number: number;
    /** @min 0 */
    numberOfElements: number;
    /** @format int32 */
    size: number;
    /** @format int64 */
    totalElements: number;
    /** @format int64 */
    totalPages: number;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseOrganisationSuggestion {
  data: {
    dimensions: SuggestedDimension[];
    note?: string | null;
    structure: Structure;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponsePageWorkflowDto {
  /** Paginated response for workflow listings (matches Spring Boot Page format) */
  data: {
    content: WorkflowDto[];
    first: boolean;
    last: boolean;
    /**
     * Current page number (0-based)
     * @format int32
     */
    number: number;
    /** @format int32 */
    numberOfElements: number;
    /** @format int32 */
    size: number;
    /** @format int64 */
    totalElements: number;
    /** @format int32 */
    totalPages: number;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponsePendingInputPage {
  data: {
    /** @min 0 */
    count: number;
    instanceId: string;
    pendingInputs: PendingInputResponse[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponsePendingStart {
  /** R2/R3 pending start response (`POST/GET /api/runtime/triggers/{id}`, `POST /sample`). */
  data: {
    app?: string | null;
    configuration?: object | null;
    createdAt: string;
    heading: string;
    id: string;
    name: string;
    payload?: object | null;
    receivedVia?: string | null;
    secondaryAction?: string | null;
    source: string;
    spaceId: string;
    status: string;
    suggestionId?: string | null;
    tags?: string[];
    updatedAt: string;
    value: string;
    valueAction?: string | null;
    waitingLine: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponsePlatformOAuthAppsResponse {
  /** Read-only list of configured platform OAuth apps allowed for this workspace (no secrets). */
  data: {
    apps: OAuthAppSummary[];
    managedBy: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseRemoveRecordsResultDto {
  /** OpenAPI-typed projection of [`runtara_environment::record_removal::RemoveRecordsResult`]. */
  data: {
    removed: RemovedRecordDto[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseReplayInstanceResponse {
  data: {
    instanceId: string;
    status: string;
    /** @format int32 */
    version: number;
    workflowId: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseRollupResponse {
  data: {
    children: SpaceRow[];
    self: Rollup;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseRunQueryResultDto {
  /** OpenAPI-typed projection of [`RunQueryResult`]. */
  data: {
    columns: string[];
    hasMore: boolean;
    rows: any[][];
    /**
     * @format int64
     * @min 0
     */
    total?: number | null;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSavedOperationView {
  data: {
    /** Generic presentation choices. No domain-specific types or transformations. */
    configuration: OperationViewConfig;
    id: string;
    /** @format int32 */
    revision: number;
    /** @format date-time */
    updatedAt: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSearchResponse {
  /** Global search response for `GET /api/runtime/search?q=`. */
  data: {
    connections?: ConnectionSummary[];
    runs: RunSummary[];
    spaces: Space[];
    workflows: WorkflowSummary[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSetupState {
  data: {
    areas: HelpArea[];
    company: SetupCompany;
    finished: boolean;
    /** @format int32 */
    page: number;
    skipped?: boolean;
    skippedAt?: string | null;
    somethingElse: string;
    structure?: null | Structure;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSpace {
  data: {
    createdAt: string;
    dimensionId?: string | null;
    icon?: string | null;
    id: string;
    name: string;
    parentId?: string | null;
    path: SpaceRef[];
    slug: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSpaceOverview {
  data: {
    attention: AttentionItem[];
    children: SpaceRow[];
    connections: ConnectionSummary[];
    rollup: Rollup;
    scope: Scope;
    workflows: WorkflowSummary[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSpaceRemoval {
  /**
   * What removing a space moved, or would move with `dryRun`: each item placed
   * in it now lives in `movedTo`, and a tag of it became `tagMovedTo`, or was
   * dropped when that is absent.
   */
  data: {
    /** @format int64 */
    connections: number;
    dryRun: boolean;
    /** @format int64 */
    members: number;
    movedTo: string;
    spaceId: string;
    tagMovedTo?: string | null;
    /** @format int64 */
    triggers: number;
    /** @format int64 */
    workflows: number;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSpacesResponse {
  data: {
    dimensions: Dimension[];
    spaces: Space[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseStarterTemplatesResponse {
  data: {
    templates: StarterTemplateDto[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseSuggestionsResponse {
  data: {
    aiTool?: null | AiTool;
    suggestions: Suggestion[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseTopicsResponse {
  /** Response payload for `PUT /api/live/clients/{clientId}/topics`. */
  data: {
    cursor: string;
    topics: string[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseUpgradableRunsPage {
  /** A page of a workflow's parked runs not on the version named. */
  data: UpgradableRuns & {
    /** Its image. */
    toImageId: string;
    /**
     * The version they would move onto.
     * @format int32
     */
    toVersion: number;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseUpgradeApplied {
  /** What a move did. */
  data: {
    /** The image it was on. */
    fromImageId: string;
    /** The run. */
    instanceId: string;
    /**
     * The row of `instance_rebinds` it wrote.
     * @format int64
     */
    rebindId: number;
    /** The image it is on now. */
    toImageId: string;
    /** Whether the run was woken to run a step now. */
    woken: boolean;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseUpgradeCheck {
  /** What a check found. */
  data: {
    /** Where the run's own version parks on replay. */
    baseline?: null | Position;
    /**
     * The steps that need a decision (the first only: a check stops there;
     * check again with a decision to find the next).
     */
    decisions: NeededDecision[];
    /** The run as the check saw it: a move is made only while it is still so. */
    fingerprint: string;
    /** The image the run is on. */
    fromImageId: string;
    /** Its name (`<workflow>:<version>…`). */
    fromImageName: string;
    /** The run. */
    instanceId: string;
    /** Records the target leaves behind. */
    orphaned: OrphanedRecord[];
    /**
     * Whether the run is explicitly paused: a move keeps it paused, and no
     * step may run on wake.
     */
    paused: boolean;
    /** Why the verdict is what it is, in order. */
    reasons: string[];
    /** Where the target parks. */
    target?: null | Position;
    /** The image the run would move onto. */
    toImageId: string;
    /** Its name. */
    toImageName: string;
    /** What the check found. */
    verdict: Verdict;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseUpgradeJob {
  /** A bulk upgrade. */
  data: {
    /**
     * Who asked for it: the user id of the caller (the same kind of id as
     * a run's `startedByUser`, which a console resolves to a name); none
     * where nobody asked.
     */
    askedBy?: string | null;
    /**
     * Runs checked.
     * @format int32
     */
    checked: number;
    /**
     * When it was asked for.
     * @format date-time
     */
    createdAt: string;
    /**
     * When it was done.
     * @format date-time
     */
    finishedAt?: string | null;
    /**
     * The job.
     * @format uuid
     */
    id: string;
    /**
     * Runs moved.
     * @format int32
     */
    moved: number;
    /** What a run does at a step that needs a decision; `None`: it stays. */
    onUpgrade?: null | OnUpgrade;
    /** Where it stands. */
    state: UpgradeJobState;
    /**
     * Runs that stay on their version.
     * @format int32
     */
    stayed: number;
    /** Its image. */
    toImageId: string;
    /**
     * The version they move onto.
     * @format int32
     */
    toVersion: number;
    /**
     * Runs moved and woken to run a step.
     * @format int32
     */
    woken: number;
    /** The workflow whose runs move. */
    workflowId: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseUpgradeJobView {
  /** A job with the runs it worked on. */
  data: UpgradeJob & {
    /** Pass as `after` for the next page; none on the last. */
    nextAfter?: string | null;
    /** A page of what it did with each run, the latest first. */
    runs: UpgradeJobRun[];
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseUserPreferences {
  /** Per-user workspace preferences. */
  data: {
    compactDensity?: boolean | null;
    defaultSpaceId?: string | null;
    studioDefaultMode?: string | null;
    theme?: string | null;
    timezone?: string | null;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseVecInvocationTrigger {
  data: {
    /**
     * Whether the trigger is currently active
     * @example true
     */
    active: boolean;
    /**
     * Where a request start is sent (HTTP triggers only): an absolute URL on
     * the API's public origin. Derived when the trigger is answered, never
     * stored.
     */
    address?: string | null;
    app?: string | null;
    /** Trigger-specific configuration in JSON format */
    configuration?: object | null;
    /**
     * Timestamp when the trigger was created
     * @example "2025-01-15T10:30:00Z"
     */
    created_at: string;
    /** User ID of the caller who created this trigger (for `Own`-scoped authorization). */
    created_by?: string | null;
    /**
     * Unique identifier for the invocation trigger (auto-generated)
     * @example "550e8400-e29b-41d4-a716-446655440000"
     */
    id: string;
    /**
     * Timestamp of the last trigger execution (system-managed)
     * @example "2025-01-15T12:00:00Z"
     */
    last_run?: string | null;
    name?: string | null;
    received_via?: string | null;
    /**
     * Remote tenant identifier for external system triggers
     * @example "remote-tenant-789"
     */
    remote_tenant_id?: string | null;
    sample_payload?: object | null;
    sample_status?: string | null;
    /**
     * Whether only a single instance of this trigger should run at a time
     * @example false
     */
    single_instance: boolean;
    space_id?: string | null;
    start_source?: string | null;
    suggestion_id?: string | null;
    tags?: string[];
    /**
     * Tenant identifier for multi-tenancy support
     * @example "tenant-123"
     */
    tenant_id?: string | null;
    /** Type of trigger */
    trigger_type: TriggerType;
    /**
     * Timestamp when the trigger was last updated
     * @example "2025-01-15T10:30:00Z"
     */
    updated_at: string;
    /**
     * Reference to the workflow to be invoked (`None` for pending start triggers).
     * @example "workflow-456"
     */
    workflow_id?: string | null;
  }[];
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseVecOperationProcess {
  data: {
    name: string;
    stateSchema: any;
    workflowId: string;
  }[];
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseVecOperationQueue {
  data: {
    actionKey: string;
    /** @format int64 */
    count: number;
    name: string;
    /** Current version metadata for display. Answer forms always use request schemas. */
    stateSchema: any;
    workflowId: string;
    workflowName: string;
  }[];
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseVecSavedOperationView {
  data: {
    /** Generic presentation choices. No domain-specific types or transformations. */
    configuration: OperationViewConfig;
    id: string;
    /** @format int32 */
    revision: number;
    /** @format date-time */
    updatedAt: string;
  }[];
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseVecUpgradeJob {
  data: {
    /**
     * Who asked for it: the user id of the caller (the same kind of id as
     * a run's `startedByUser`, which a console resolves to a name); none
     * where nobody asked.
     */
    askedBy?: string | null;
    /**
     * Runs checked.
     * @format int32
     */
    checked: number;
    /**
     * When it was asked for.
     * @format date-time
     */
    createdAt: string;
    /**
     * When it was done.
     * @format date-time
     */
    finishedAt?: string | null;
    /**
     * The job.
     * @format uuid
     */
    id: string;
    /**
     * Runs moved.
     * @format int32
     */
    moved: number;
    /** What a run does at a step that needs a decision; `None`: it stays. */
    onUpgrade?: null | OnUpgrade;
    /** Where it stands. */
    state: UpgradeJobState;
    /**
     * Runs that stay on their version.
     * @format int32
     */
    stayed: number;
    /** Its image. */
    toImageId: string;
    /**
     * The version they move onto.
     * @format int32
     */
    toVersion: number;
    /**
     * Runs moved and woken to run a step.
     * @format int32
     */
    woken: number;
    /** The workflow whose runs move. */
    workflowId: string;
  }[];
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseVecWorkflowState {
  data: {
    description?: string | null;
    name?: string | null;
    /**
     * Number of active records (non-removed labels) for this workflow, when runtime is available.
     * @format int64
     * @min 0
     */
    recordCount?: number | null;
    slug?: string | null;
    /**
     * The newest version's state schema: each field's type, label and
     * description, with nested `properties` and array `items`.
     */
    stateSchema: object;
    /**
     * Most recent record state update (or creation) timestamp, when runtime is available.
     * @format date-time
     */
    updatedAt?: string | null;
    workflowId: string;
  }[];
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseVecWorkflowVersionInfoDto {
  data: {
    /**
     * Raw compilation status from `workflow_compilations.compilation_status`.
     * `"success"`, `"failed"`, or `"pending"`. Null when the worker has
     * never written a row for this version (brand-new save). Lets the UI
     * distinguish "build failed, retry available" from "compile worker
     * hasn't picked it up yet".
     */
    compilationStatus?: string | null;
    /** Whether this version has been compiled */
    compiled: boolean;
    /** Timestamp when this version was compiled (RFC3339 format, null if not compiled) */
    compiledAt?: string | null;
    createdAt: string;
    /**
     * Error message recorded by the worker when compilation failed. Only
     * populated when `compilationStatus == "failed"`.
     */
    errorMessage?: string | null;
    /** Whether this is the current/active version used for execution */
    isActive: boolean;
    /**
     * Linear memory the compiled workflow allocates when it starts, in
     * bytes: its memory tier must be at least this. Null if the version
     * isn't compiled or was compiled before the floor was recorded.
     * @format int64
     */
    memoryFloorBytes?: number | null;
    /**
     * Size of the generated workflow-logic crate source files in bytes
     * (Cargo.toml + src/lib.rs + wit/world.wit + workflow.wac). Useful for
     * gauging how large the codegen output is for a workflow. Null when
     * the version pre-dates the column being added.
     * @format int32
     */
    packageSize?: number | null;
    updatedAt: string;
    versionId: string;
    /** @format int32 */
    versionNumber: number;
    /**
     * Size of the composed `workflow.wasm` binary in bytes. Populated on
     * successful compile; null if the version isn't compiled.
     * @format int32
     */
    wasmSize?: number | null;
    workflowId: string;
  }[];
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkflowActionReceipt {
  /** Public acknowledgement deliberately omits the top-level accepted response payload. */
  data: {
    /** @format date-time */
    acceptedAt: string;
    decision?: null | DecisionDto;
    receiptId: string;
    requestId: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkflowDto {
  data: {
    created: string;
    /**
     * The active/current version that will be used when executing this workflow
     * Can be set explicitly via the set-current-version endpoint, otherwise defaults to latest_version
     * @format int32
     */
    currentVersionNumber: number;
    description: string;
    executionGraph: any;
    /** @format int64 */
    executionTime?: number | null;
    /** @format int64 */
    executionTimeout?: number | null;
    finished?: string | null;
    id: string;
    inputSchema: any;
    /**
     * The highest version number that exists for this workflow
     * @format int32
     */
    lastVersionNumber: number;
    /** Optional visual canvas layout sidecar decoupled from `lispSource`. */
    layoutSidecar?: any;
    /** Native DSL 4.0 Lisp workflow source when authored in Lisp. */
    lispSource?: string | null;
    /**
     * Linear memory a run of this version may use, in MiB.
     * @format int32
     * @min 0
     */
    memoryMb?: number;
    name: string;
    /** Visual notes/annotations for the workflow canvas */
    notes?: Note[];
    outputSchema: any;
    /**
     * Folder path for organization (e.g., "/Sales/Shopify/")
     * Defaults to "/" (root folder)
     */
    path?: string;
    publishedAgent?: null | PublishedWorkflowAgentDto;
    /**
     * Stable, per-tenant-unique capability id — the workflow-as-agent exports
     * `runtara:agent-<slug>/capabilities`. Auto-derived from the name at
     * create time, editable via the dedicated slug endpoint, never re-derived
     * on rename. `None` only for rows created before the slug backfill ran.
     */
    slug?: string | null;
    spaceId?: string | null;
    started?: string | null;
    /**
     * Typed state a run of this version exposes (`executionGraph.stateSchema`).
     * A declaration only; `{}` when the version declares none.
     */
    stateSchema?: any;
    tags?: string[];
    updated: string;
    /** Default variable values (can be overridden at execution time) */
    variables?: any;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkflowFromTriggerResponse {
  /** Response data for `POST /api/runtime/triggers/{id}/workflow`. */
  data: {
    editorUrl: string;
    runId: string;
    workflow: WorkflowSummary;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkflowInstanceDto {
  data: {
    /**
     * Runtime finish timestamp used by completion-date filters. May also be
     * present for a suspended attempt; absent until the runtime records it.
     */
    completedAt?: string | null;
    created: string;
    /** Currently open human decision request ID, if waiting on a signal/decision. */
    decisionId?: string | null;
    /**
     * Wall-clock duration in milliseconds (`null` while the run is live).
     * @format int64
     */
    durationMs?: number | null;
    /**
     * Instance-level failure reason. Carries the host-side crash reason (e.g. a
     * guest trap such as "guest memory limit exceeded") for runs that died without
     * the SDK reporting a terminal status, so the failure is not silent in the API.
     */
    error?: string | null;
    /** Latest failed step's structured error, batched into list results. */
    errorSummary?: null | OperationErrorSummary;
    /** @format double */
    executionDurationSeconds?: number | null;
    /**
     * Where a live execution stands: `running`, `waiting_in_process` (its
     * resources stay allocated while it waits), `suspended` (resources
     * released, wakes on its own) or `paused` (only a resume relaunches it).
     * Absent (`null`) for an execution that is not live.
     */
    executionPhase?: null | ExecutionPhase;
    /**
     * 1-based number of the step that failed when `status == "failed"`.
     * @format int32
     */
    failedStep?: number | null;
    /**
     * What the run's guest wrote to stdout and stderr, as its runner captured
     * it (the first capture is kept). Only on a single execution's detail;
     * absent when the runner keeps no capture, as for a durable embedded run.
     */
    guestOutput?: string | null;
    /** Whether this execution has pending human input requests (a step waiting for a signal) */
    hasPendingInput?: boolean;
    id: string;
    inputs: InstanceInputs;
    /** @format double */
    maxMemoryMb?: number | null;
    outputs?: any;
    /**
     * The execution whose `control:start` step started this one; absent for
     * executions started any other way.
     */
    parentInstanceId?: string | null;
    /**
     * Effective within-tenant permission set narrowing what this run (and any
     * children it starts) may reach. Absent when the run holds unrestricted
     * tenant authority.
     */
    permissions?: object | null;
    /** @format double */
    processingOverheadSeconds?: number | null;
    /** @format double */
    queueDurationSeconds?: number | null;
    /** UTC timestamp of the most recent manual retry-from-step, if any. */
    retriedAt?: string | null;
    /**
     * 1-based step number requested on the most recent manual retry-from-step, if any.
     * @format int32
     */
    retriedFromStep?: number | null;
    /** Optional immutable label supplied when the execution starts. */
    runLabel?: string | null;
    /** Space ID containing the workflow, if assigned. */
    spaceId?: string | null;
    /** Space path below top-level dimension (`""` when directly inside the top space). */
    spacePath?: string | null;
    /** UTC timestamp when execution actually started running (falls back to creation time when queued). */
    startedAt?: string | null;
    /** Trigger / initiator kind (`manual`, `schedule`, `webhook`, `child_run`, `sample`, `unknown`). */
    startedBy?: string | null;
    /** UTC timestamp when the run was initiated. */
    startedByAt?: string | null;
    /** The person who asked for the run (their subject), when one did. */
    startedByUser?: string | null;
    /**
     * The run's published state, as its SetState steps wrote it (declared by
     * the workflow's `stateSchema`). Query lists return only explicitly selected fields.
     */
    state?: any;
    /** When the published state last changed (RFC 3339). */
    stateUpdatedAt?: string | null;
    /** Current execution status */
    status: RunStatus;
    /** Human-readable status subtitle (failure error, wait reason, pause note, etc.). */
    statusText?: string | null;
    steps?: WorkflowStepDto[];
    /**
     * Why a `suspended` execution is not running; absent otherwise. Only a
     * `paused` run needs a resume: the others wake on their own (a signal,
     * the runs they wait on, a timer, or recovery).
     */
    suspensionReason?: null | SuspensionReason;
    tags?: string[];
    /** Reason for termination (set for all terminal states including successful completion) */
    terminationType?: null | TerminationType;
    updated: string;
    /**
     * Each time the run was moved onto another version of its workflow
     * while it was parked (an upgrade), oldest first. Absent for a run
     * never moved: it runs the version it started on.
     */
    upgrades?: RunUpgradeRecord[];
    /** @format int32 */
    usedVersion: number;
    /**
     * Workflow version number (alias for `usedVersion` on `RunDetail`).
     * @format int32
     */
    version?: number | null;
    /**
     * What the execution waits for, while it waits for its run label: the
     * label, the run holding it, and how many runs wait ahead of it.
     */
    waitingFor?: object | null;
    workflowId: string;
    /** Workflow name (populated when listing all executions) */
    workflowName?: string | null;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkflowOverviewData {
  data: {
    attention: AttentionItem[];
    connections: ConnectionSummary[];
    handsWorkTo?: null | WorkflowSummary;
    startedFrom: WorkflowSummary[];
    steps: WorkflowStepSummary[];
    /** @format int32 */
    version: number;
    workflow: WorkflowSummary;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkflowRuntimeActionPage {
  data: {
    actions: WorkflowRuntimeAction[];
    page: WorkflowRuntimeActionPageInfo;
    workflowId: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkspace {
  data: {
    description: string;
    host: string;
    me: WorkspaceMe;
    name: string;
    tenantId: string;
    timeZone: string;
    topSpaceId: string;
  };
  message: string;
  success: boolean;
}

/** Generic API response wrapper */
export interface ApiResponseWorkspaceLimitsResponse {
  /** Read-only workspace operational limits and current usage. */
  data: {
    /** Configured operational limits for a workspace (`None` means unlimited). */
    limits: WorkspaceLimitsDto;
    managedBy: string;
    /** Live resource usage counts for a workspace. */
    usage: WorkspaceUsageDto;
  };
  message: string;
  success: boolean;
}

export type AttentionItem =
  | {
      at: string;
      kind: "failure";
      runId: string;
      spacePath: string;
      text: string;
      workflowId: string;
      workflowName: string;
    }
  | {
      at: string;
      decisionId: string;
      kind: "decision";
      question: string;
      runId?: string;
      spacePath: string;
      workflowId?: string;
      workflowName?: string;
    };

export interface BatchCreateSpaceItem {
  dimensionId: string;
  name: string;
  parentId?: string | null;
  parentRef?: string | null;
  ref: string;
}

export interface BatchCreateSpacesRequest {
  spaces: BatchCreateSpaceItem[];
}

export interface BatchCreateSpacesResponse {
  refs: Partial<Record<string, string>>;
  spaces: Space[];
}

export interface BatchInvalidItemDto {
  code: string;
  decisionId: string;
  reason?: string | null;
}

/** Response payload for `GET /api/runtime/blobs/{blobId}/preview-url`. */
export interface BlobPreviewUrlResponse {
  activeMime: boolean;
  contentType: string;
  /** @format date-time */
  expiresAt: string;
  filename?: string | null;
  mode: string;
  url: string;
}

/**
 * Opaque, tenant-scoped reference to a binary object stored in Runtara's
 * `BlobStore` (Tier 1 platform scratch or Tier 2 workspace BYO storage).
 */
export interface BlobRef {
  /** Opaque blob identifier (`blob_<uuidv7>`). */
  $runtaraBlob: string;
  /** MIME media type (e.g. `application/pdf`, `image/png`, `application/octet-stream`). */
  contentType: string;
  /** Optional original filename (informational; sanitized before HTTP headers). */
  filename?: string | null;
  /** 64-character lowercase hex SHA-256 digest of the raw bytes, once committed. */
  sha256?: string | null;
  /**
   * Exact committed byte length of the underlying binary object.
   * @format int64
   * @min 0
   */
  sizeBytes: number;
}

/** Request payload for `POST /api/runtime/blobs/upload-init`. */
export interface BlobUploadInitRequest {
  contentType?: string;
  filename?: string | null;
  idempotencyKey?: string | null;
  /**
   * @format int64
   * @min 0
   */
  sizeBytes?: number | null;
}

/** Response payload for `POST /api/runtime/blobs/upload-init`. */
export interface BlobUploadInitResponse {
  alreadyReady?: boolean;
  blobId: string;
  blobRef?: null | BlobRef;
  /** @format date-time */
  expiresAt: string;
  /**
   * @format int64
   * @min 0
   */
  maxBytes: number;
  /** `"presigned_put"`, `"engine_proxy"`, or `"already_ready"`. */
  uploadMode: string;
  uploadUrl?: string | null;
}

/** Summary returned after streaming blob bytes into the engine. */
export interface BlobUploadWritten {
  blobId: string;
  sha256: string;
  /**
   * @format int64
   * @min 0
   */
  sizeBytes: number;
}

/**
 * API-compatible capability field info.
 * Used for agent inputs and workflow input/output schemas.
 */
export interface CapabilityField {
  default?: any;
  description?: string | null;
  displayName?: string | null;
  enum?: string[] | null;
  example?: any;
  format?: string | null;
  items?: null | FieldTypeInfo;
  name: string;
  required: boolean;
  /**
   * JSON Schema for complex object types (e.g., ConditionExpression)
   * Provides detailed structure hints for strongly-typed objects.
   */
  schema?: any;
  /** One plain sentence for a person filling it in; `description` when absent. */
  summary?: string | null;
  type: string;
}

/** API-compatible capability info */
export interface CapabilityInfo {
  /** For AI agents and tools: what it does and how to call it. */
  description?: string | null;
  displayName?: string | null;
  hasSideEffects: boolean;
  id: string;
  inputType: string;
  inputs: CapabilityField[];
  isIdempotent: boolean;
  /**
   * Known errors this capability can return.
   * Used for tooling hints and documentation.
   */
  knownErrors?: KnownErrorInfo[];
  name: string;
  /**
   * API-compatible field type info.
   * Describes the type of a field, including nested structures.
   */
  output: FieldTypeInfo;
  rateLimited: boolean;
  /** One plain sentence for a person choosing it; `description` when absent. */
  summary?: string | null;
  /**
   * May answer with a typed suspension instead of a result. Omitted when
   * false, so existing catalogs stay byte-identical.
   */
  suspends?: boolean;
  /**
   * Semantic tags for capability classification and filtering.
   * Well-known tags: "memory:read", "memory:write".
   */
  tags?: string[];
  /**
   * For a workflow-agent: the published workflow version it runs and
   * whether that version may park. A caller runs one that may park as a
   * child run of its own, not composed into its own Store.
   */
  workflowRun?: null | WorkflowRunTarget;
}

/** One capability of one agent. */
export interface CapabilityRef {
  agentId: string;
  capabilityId: string;
}

/** Body of `POST /api/runtime/capabilities/schemas`: at most 100. */
export interface CapabilitySchemasRequest {
  capabilities: CapabilityRef[];
}

/**
 * The capabilities asked for, each with its full schema, under its agent:
 * each agent as `GET /api/runtime/agents/{name}` answers it, with only the
 * capabilities asked for, which is what the in-browser validator's
 * `addAgentCapabilities` takes. Those not found are listed apart.
 */
export interface CapabilitySchemasResponse {
  agents: AgentInfo[];
  notFound: CapabilityRef[];
}

/** One agent's matches in a capability search. */
export interface CapabilitySearchGroup {
  /**
   * An agent as the catalog's listing and search answer it: what it is, what
   * connections it takes, how many capabilities it has. No capability's schema.
   */
  agent: CatalogAgentSummary;
  /** Its best matching capabilities, at most `per_agent`. */
  capabilities: CapabilitySummary[];
  /**
   * More of this agent's matches: pass as `cursor`, with the same `q`, to
   * `GET /api/runtime/agents/{name}/capabilities`. `null` when there are
   * no more.
   */
  nextCursor?: string | null;
}

/** A page of a capability search, grouped by agent, best match first. */
export interface CapabilitySearchResponse {
  groups: CapabilitySearchGroup[];
  /** Pass as `cursor` for the next page of groups; `null` on the last. */
  nextCursor?: string | null;
}

/**
 * A capability as the catalog's listing and search answer it, without its
 * input and output schemas (`GET /api/runtime/agents/{name}/capabilities/{capability_id}`
 * and `POST /api/runtime/capabilities/schemas` answer those).
 */
export interface CapabilitySummary {
  /**
   * The connection types this capability takes, each with its own display
   * name: those its `connection:<id>` tags name, else its agent's
   * `integrationIds`. Empty for a capability of an agent that takes none.
   * Only types this deployment offers are listed.
   */
  connectionTypes?: ConnectionTypeRef[];
  /** For AI agents and tools: what it does and how to call it. */
  description?: string | null;
  displayName?: string | null;
  hasSideEffects: boolean;
  /** The id an Agent step's `capabilityId` takes (e.g. `http-request`). */
  id: string;
  name: string;
  /**
   * One plain sentence for a person choosing it. Show `description` where
   * it is absent.
   */
  summary?: string | null;
  tags?: string[];
}

/**
 * An agent as the catalog's listing and search answer it: what it is, what
 * connections it takes, how many capabilities it has. No capability's schema.
 */
export interface CatalogAgentSummary {
  /** @min 0 */
  capabilityCount: number;
  description: string;
  hasSideEffects: boolean;
  id: string;
  /** Connection types this agent can use (see [`AgentSummary`]). */
  integrationIds: string[];
  name: string;
  /**
   * A workflow the tenant published as an agent, rather than one the
   * server loaded.
   */
  published: boolean;
  supportsConnections: boolean;
}

/** One row of a checkpoint page. */
export interface CheckpointMetadataDto {
  operation: string;
  /**
   * @format int64
   * @min 0
   */
  resultSize: number;
  resultType: string;
  /**
   * Position in the full ordered list, not within this page: with
   * `size=20`, `page=2` starts at `seq` 40.
   *
   * Derived from the offset that was asked for rather than from the row
   * itself, so it identifies a row only within one request. Checkpoints
   * written or removed between two requests shift the list under the
   * offset, and a row can then repeat or be missed across pages — a
   * property of offset pagination, not of this field.
   * @format int64
   * @min 0
   */
  seq: number;
  stepId?: string | null;
}

export interface CloneWorkflowRequest {
  name: string;
  spaceId?: string | null;
}

/**
 * Response body for the compilation-progress endpoint. Mirrors the Redis
 * hash plus terminal state from `workflow_compilations`.
 */
export interface CompilationProgressResponse {
  /** Error message when status is `failed`. */
  errorMessage?: string | null;
  /** Image ID after successful registration. */
  imageId?: string | null;
  /** Free-text message ("Compiling agent-foo", "Linking workflow components", …). */
  message?: string | null;
  /** Stage name when status is `queued` or `in_progress`, else `null`. */
  stage?: string | null;
  /**
   * 1-based stage index when in progress.
   * @format int32
   * @min 0
   */
  stageIndex?: number | null;
  /**
   * Epoch millis when this compilation entered the queue.
   * @format int64
   */
  startedAt?: number | null;
  /** One of `queued`, `in_progress`, `success`, `failed`, `unknown`. */
  status: string;
  /**
   * Total number of stages (constant for now).
   * @format int32
   * @min 0
   */
  totalStages?: number | null;
  /**
   * Epoch millis of the last stage update.
   * @format int64
   */
  updatedAt?: number | null;
}

export interface CompileWorkflowResponse {
  binaryChecksum: string;
  /** @min 0 */
  binarySize: number;
  message: string;
  success: boolean;
  timestamp: string;
  translatedPath: string;
  version: string;
  workflowId: string;
}

/**
 * An argument to a condition operation.
 * Can be a nested expression or a mapping value (reference or immediate).
 *
 * Uses untagged serialization to avoid duplicate "type" fields when nesting
 * expressions (since both ConditionExpression and MappingValue use internally-tagged enums).
 * The deserializer distinguishes variants by structure:
 * - Expression: has `op` (the `"operation"` tag is optional), or carries the
 *   `"value"` tag
 * - Value: any other object, read as a mapping value (its `type` is a hint)
 */
export type ConditionArgument = ConditionExpression | MappingValue;

/**
 * A condition expression for conditional branching.
 * Can be either an operation (with operator and arguments) or a simple value check.
 *
 * The `type` tag is optional: an object with `op` is an operation, and any
 * other object is a value. A value condition may therefore use `type` for a
 * reference's type hint instead of the tag, which a tagged value can't carry
 * (both are the `type` key). A value with a hint is written without the tag:
 *
 * ```json
 * {"condition": {"valueType": "reference", "value": "data.count", "type": "integer"}}
 * ```
 */
export type ConditionExpression =
  | (ConditionOperation & {
      type: "operation";
    })
  | (MappingValue & {
      type: "value";
    });

/** An operation in a condition expression */
export interface ConditionOperation {
  /**
   * The arguments to the operator (1+ depending on operator).
   * Each argument can be a nested expression or a value (reference/immediate).
   */
  arguments: ConditionArgument[];
  /** The operator (AND, OR, GT, EQ, STARTS_WITH, etc.) */
  op: ConditionOperator;
}

/** DTO for returning auth type metadata to the frontend */
export interface ConnectionAuthTypeDto {
  /** Short description of this authentication type */
  description: string;
  /** Human-readable display name */
  displayName: string;
  /** Auth type identifier (snake_case) */
  id: string;
}

/** DTO for returning category metadata to the frontend */
export interface ConnectionCategoryDto {
  /** Short description of what this category covers */
  description: string;
  /** Human-readable display name */
  displayName: string;
  /** Category identifier (snake_case) */
  id: string;
}

/** A non-secret description of one tenant-owned connection. */
export interface ConnectionDescriptor {
  connectionId: string;
  connectionSubtype?: string | null;
  integrationId: string;
  /**
   * Explicitly safe, integration-owned metadata. It must never contain
   * connection parameters, credentials, tokens, or resolved auth headers.
   */
  metadata?: any;
  /** Connection-local resource names advertised by the owning extractor. */
  resources?: ConnectionResourceDefinition[];
  status: ConnectionStatus;
}

/**
 * Connection DTO - Used for GET/LIST responses
 * SECURITY: Does NOT include connection_parameters field
 */
export interface ConnectionDto {
  connectionSubtype?: string | null;
  createdAt: string;
  /** Agent/operator ids this connection is the tenant default for. */
  defaultFor?: string[];
  /** Safe edit projection. Present only on the single-connection endpoint. */
  editProjection?: null | ConnectionEditProjection;
  /**
   * OAuth grant health. Present only for interactive-OAuth types on the
   * single-connection endpoint. Booleans + timestamps only — never secrets.
   */
  grantState?: null | ConnectionGrantState;
  id: string;
  integrationId?: string | null;
  rateLimitConfig?: null | RateLimitConfigDto;
  /** Rate limit statistics for the requested time period (only included when requested) */
  rateLimitStats?: null | PeriodStatsDto;
  /** Dynamic resources advertised by the connection-specific extractor. */
  resources?: ConnectionResourceDefinition[];
  /** Home space id for organizing connections in the console. */
  spaceId?: string | null;
  status: ConnectionStatus;
  /** Space tag ids assigned to this connection. */
  tags?: string[];
  tenantId: string;
  title: string;
  updatedAt: string;
  /** Workflows using this connection (populated on `GET /connections/{id}`). */
  usedBy?: object[] | null;
  validUntil?: string | null;
}

/** Safe editable view of connection parameters. */
export interface ConnectionEditProjection {
  /** Configuration state for secret fields, without their values. */
  secretState: Partial<Record<string, ConnectionSecretState>>;
  /** Current values for fields with `read_write` or `read` access. */
  values: any;
  /** Optimistic concurrency token. This is the connection's `updatedAt` value. */
  version: string;
}

/**
 * Standard error payload returned by connection endpoints.
 *
 * Runtime handlers return arbitrary `serde_json::Value` errors; this struct
 * exists to give OpenAPI consumers a documented shape.
 */
export interface ConnectionErrorResponse {
  code?: string;
  error: string;
  message?: string | null;
  success: boolean;
}

/**
 * Connection-owned persistence and authorization behavior for one field.
 *
 * This intentionally stays outside the shared form model: it governs secret
 * storage and provider authorization lifecycle, not presentation/validation.
 */
export interface ConnectionFieldBehavior {
  /** An existing value may be removed through an explicit patch operation. */
  clearable: boolean;
  /** Changing or clearing this field invalidates captured authorization. */
  requiresReauthorization: boolean;
}

/**
 * Non-sensitive OAuth authorization state for a connection. Derived from the
 * stored parameters without exposing token values.
 */
export interface ConnectionGrantState {
  /** RFC3339 timestamp of the last successful authorization, if known. */
  authorizedAt?: string | null;
  /** An access token is currently stored. */
  hasAccessToken: boolean;
  /** A refresh token is stored (the grant can renew itself). */
  hasRefreshToken: boolean;
  /** RFC3339 expiry of the current access token, if known. */
  tokenExpiresAt?: string | null;
}

/** What to seal a request's secrets under, before it is saved. */
export interface ConnectionOfferResponse {
  /**
   * The connection the secrets are sealed for. For a new connection, the
   * id to save it with (`connectionId`).
   */
  connectionId: string;
  /**
   * Each secret the request marks as entered, with the name to give it
   * in the object that is sealed. They are the same, except that an MCP
   * connection's extra header `extra_headers.<name>` has a name made for
   * it.
   */
  fields?: Partial<Record<string, string>>;
  /**
   * When the offer stops being taken, in seconds since the Unix epoch.
   * @format int64
   * @min 0
   */
  notAfter?: number | null;
  /**
   * seal's offer, to pass to the sealer as it is: `public_key`, `kid`,
   * `keyset`, `item`, `field` and `policy`. Null if the request marks no
   * secret as entered, and then it is saved with no `sealedSecrets`.
   */
  offer?: object | null;
  success: boolean;
}

export interface ConnectionOverviewData {
  connection: ConnectionSummary;
  usedBy: WorkflowSummary[];
}

/** Explicit descriptor-aware connection parameter operations. */
export interface ConnectionParameterPatch {
  /** Fields to remove explicitly. Blank strings never imply clearing. */
  clear?: string[];
  /** New values for ordinary `read_write` fields. */
  set?: Partial<Record<string, any>>;
  /**
   * Replacement values for `write` fields. Secrecy is independent from
   * access, so values remain typed JSON rather than a secret-only string map.
   */
  write?: Partial<Record<string, any>>;
}

/** One resource catalog exposed by a connection-specific extractor. */
export interface ConnectionResourceDefinition {
  description: string;
  /** Connection-local name, for example `models` or `sqs.queues`. */
  name: string;
}

/** One normalized option returned by a connection-backed extractor. */
export interface ConnectionResourceItem {
  description?: string | null;
  label: string;
  metadata?: any;
  value: any;
}

/** A normalized, optionally paginated resource-discovery result. */
export interface ConnectionResourcePage {
  expiresAt?: string | null;
  fetchedAt: string;
  items: ConnectionResourceItem[];
  nextCursor?: string | null;
  stale?: boolean;
}

/** Generic request for connection-backed resources. */
export interface ConnectionResourceRequest {
  cursor?: string | null;
  /**
   * @format int32
   * @min 0
   */
  limit?: number | null;
  resourceName: string;
  /**
   * Optional free-text narrowing. The connection extractor translates it
   * to the provider's native search/prefix behavior.
   */
  search?: string | null;
}

/** Response for single connection operations */
export interface ConnectionResponse {
  /**
   * Connection DTO - Used for GET/LIST responses
   * SECURITY: Does NOT include connection_parameters field
   */
  connection: ConnectionDto;
  success: boolean;
}

/** Non-sensitive state for one secret connection field. */
export interface ConnectionSecretState {
  clearable: boolean;
  configured: boolean;
}

export interface ConnectionSummary {
  app: string;
  credentials: string;
  health: StatusLabel;
  id: string;
  needsAttention: boolean;
  owner?: null | OwnerRef;
  shares: string[];
  spaceId: string;
  spacePath: string;
  status: string;
  tags: string[];
  title: string;
  /** @format int64 */
  usedBy: number;
  validUntil?: string | null;
}

/** The answer of `POST /connections/{id}/test` and `POST /connections/test`. */
export interface ConnectionTestResult {
  /** @format date-time */
  checkedAt: string;
  /**
   * @format int64
   * @min 0
   */
  durationMs: number;
  /** One plain sentence to show: no secret, nothing of the provider's body. */
  message: string;
  /**
   * The HTTP status the provider answered with, where it answered.
   * @format int32
   * @min 0
   */
  providerStatus?: number | null;
  /** What a test found. */
  result: TestResult;
  /**
   * The connection's status after the test; absent for a connection not
   * saved yet.
   */
  status?: string | null;
}

/** A connection type with its parameter schema */
export interface ConnectionTypeDto {
  /** Category for grouping (e.g., "ecommerce", "file_storage", "llm") */
  category?: string | null;
  /** Default rate limit configuration for this connection type (if applicable) */
  defaultRateLimitConfig?: null | RateLimitConfigDto;
  /** Description of this connection type, for AI agents and tools (MCP) */
  description?: string | null;
  /** Display name for UI */
  displayName: string;
  /** Connection-domain behavior keyed by canonical form field name. */
  fieldBehaviors: Partial<Record<string, ConnectionFieldBehavior>>;
  /** Canonical schema-driven form generated from the connection descriptor. */
  formDefinition: FormDefinition;
  /**
   * Icon for a connection type an agent declared: an https URL (a CDN)
   * to load as an image. Absent for built-in types.
   */
  iconUrl?: string | null;
  /** Unique identifier for this connection type */
  integrationId: string;
  /**
   * OAuth apps the platform registered for this type that the calling
   * tenant may connect with, in place of its own client credentials.
   */
  managedApps?: OAuthAppSummary[];
  /** OAuth2 configuration (only for auth_type = oauth2_authorization_code) */
  oauthConfig?: null | OAuthConfigDto;
  /**
   * The fields a caller sends sealed: each is saved as `{"$entered": true}`
   * with its value in `sealedSecrets`, and refused readable. Not every
   * field the form marks secret is one: a certificate or a client's id is
   * kept off the screen and still sent as it is. Besides these, each value
   * of an MCP connection's `extra_headers` is sent sealed.
   */
  sealedFields: string[];
  /**
   * One plain sentence for a person choosing the app. Show `description`
   * where it is absent.
   */
  summary?: string | null;
  /**
   * Whether a connection of the type can be tested
   * (`POST /connections/{id}/test`).
   */
  testable?: boolean;
  /**
   * Whether a connection of the type can be tested before it is saved
   * (`POST /connections/test`). Implies `testable`.
   */
  testableBeforeSave?: boolean;
  /**
   * The `sealedFields` whose values a caller can trim before sealing them:
   * keys and tokens a provider issued, which never begin or end with
   * whitespace. A pasted one often ends in a newline or a space, and the
   * server cannot trim what it cannot read, so only a caller that reads
   * this list trims them; one that does not seals them as entered. The
   * others, like a password, are sealed as typed. A readable field is
   * trimmed by the server.
   */
  trimmedFields?: string[];
}

/** A connection type a capability takes. */
export interface ConnectionTypeRef {
  /** The connection type's own display name (e.g. `Anthropic`). */
  displayName: string;
  /** The connection type's id (a connection's `integrationId`). */
  integrationId: string;
}

/** Response for getting a single connection type */
export interface ConnectionTypeResponse {
  /** A connection type with its parameter schema */
  connectionType: ConnectionTypeDto;
  success: boolean;
}

export interface CreateApiKeyRequest {
  /** Optional expiration time */
  expires_at?: string | null;
  /** Human-readable name for the key */
  name: string;
  /**
   * How much of the issuing user's role this key may exercise. Omitted (or `full`) means no
   * narrowing — today's behavior. An unrecognized value is rejected rather than ignored, so
   * a client asking for a scope this build doesn't know never silently gets a full key.
   */
  scope?: null | ApiKeyScope;
}

export type CreateApiKeyResponse = ApiKey & {
  /** The plaintext API key — shown only once, store it securely */
  key: string;
};

/** Create connection request */
export interface CreateConnectionRequest {
  /**
   * The id the connection will have: the one an offer gave
   * (`POST /connections/offer`). Required when the request enters a
   * secret, since the secrets were sealed for that connection.
   */
  connectionId?: string | null;
  connectionParameters?: any;
  connectionSubtype?: string | null;
  defaultFor?: string[] | null;
  /** Connection type identifier that maps to a connection schema (e.g., openai_api_key, http_bearer, mcp) */
  integrationId?: string | null;
  rateLimitConfig?: null | RateLimitConfigDto;
  /**
   * The secrets this request enters, sealed under the offer made for it:
   * one envelope holding a JSON object of field name to value. A secret is
   * never sent readable: its field in `connectionParameters` holds
   * `{"$entered": true}` and its value is in here.
   */
  sealedSecrets?: object | null;
  /** Optional home space id for organizing connections in the console. */
  spaceId?: string | null;
  /** Optional space tag ids in secondary dimensions. */
  tags?: string[] | null;
  title: string;
  validUntil?: string | null;
}

/** Response for create operation */
export interface CreateConnectionResponse {
  connectionId: string;
  message: string;
  success: boolean;
}

export interface CreateDimensionRequest {
  key: string;
  name: string;
  noneLabel: string;
  noun: string;
}

/**
 * Request payload for `POST /api/runtime/triggers`: creates either a
 * workflow-bound invocation trigger or a pending start trigger before a
 * workflow exists.
 */
export type CreateInvocationTriggerBody =
  | CreateInvocationTriggerRequest
  | IssueStartRequest;

/** Request payload for creating a new invocation trigger */
export interface CreateInvocationTriggerRequest {
  /**
   * Whether the trigger should be active upon creation
   * @example true
   */
  active?: boolean;
  /**
   * External app name for `APPLICATION` triggers (e.g. `"Shopify"`, `"Stripe"`).
   * @example "Shopify"
   */
  app?: string | null;
  /** Trigger-specific configuration in JSON format */
  configuration?: object | null;
  /**
   * What people call the start (shown on the runs it starts)
   * @example "Orders from the shop"
   */
  name?: string | null;
  /**
   * Remote tenant identifier for external system triggers
   * @example "remote-tenant-789"
   */
  remote_tenant_id?: string | null;
  /**
   * Whether only a single instance of this trigger should run at a time
   * @example false
   */
  single_instance?: boolean;
  /** Optional Space ID for this trigger (inherits the target workflow's Space when omitted). */
  space_id?: string | null;
  /** Optional secondary-dimension tag Space IDs (inherits the target workflow's tags when omitted). */
  tags?: string[] | null;
  /** Type of trigger */
  trigger_type: TriggerType;
  /**
   * Reference to the workflow to be invoked
   * @example "workflow-456"
   */
  workflow_id: string;
}

/** Response payload inside `ApiResponse` for `POST /api/runtime/triggers`. */
export type CreateInvocationTriggerResult = InvocationTrigger | PendingStart;

export interface CreateOrganisationDimension {
  key: string;
  name: string;
  noneLabel: string;
  noun: string;
  values?: string[];
}

export interface CreateOrganisationRequest {
  dimensions?: CreateOrganisationDimension[];
  structure: Structure;
}

export interface CreateOrganisationResponse {
  dimensions: Dimension[];
  spaces: Space[];
}

export interface CreateSpaceRequest {
  dimensionId?: string | null;
  icon?: string | null;
  name: string;
  parentId: string;
}

/** Request body for `POST /api/runtime/triggers/{id}/workflow`. */
export interface CreateWorkflowFromTriggerRequest {
  name?: string | null;
  open?: boolean;
  suggestionId?: string | null;
}

export interface CreateWorkflowRequest {
  description?: string;
  /** Canvas layout sidecar for `lispSource`. */
  layoutSidecar?: any;
  /**
   * Lisp source for the first version, validated as an update's is. Without it the first
   * version is empty.
   */
  lispSource?: string | null;
  /**
   * Linear memory a run may use, in MiB (default 256).
   * @format int32
   * @min 0
   */
  memoryMb?: number | null;
  /** Deprecated: a memory preset (S 8, M 64, L 128, XL 256 MiB). Use `memoryMb`. */
  memoryTier?: null | MemoryTier;
  name: string;
  /**
   * Capability id override (lowercase kebab, ≤64 chars). Auto-derived from
   * the name when absent; a supplied slug that is taken or reserved is a 409.
   */
  slug?: string | null;
  spaceId?: string | null;
  tags?: string[] | null;
}

export type DecisionAnswerDto =
  | {
      default: any;
      field: string;
      kind: "choice";
      options: DecisionAnswerOptionDto[];
    }
  | {
      kind: "form";
      schema: Partial<Record<string, any>>;
    };

export interface DecisionAnswerOptionDto {
  effect?: string | null;
  label: string;
  value: any;
}

export interface DecisionAnsweredDto {
  /** @format date-time */
  at: string;
  by: string;
  label: string;
  note?: string | null;
  value: any;
}

export type DecisionAssigneeDto =
  | {
      kind: "person";
      name: string;
      personId: string;
    }
  | {
      kind: "team";
      teamId: string;
      teamName: string;
    };

export interface DecisionDeadlineDto {
  /** @format date-time */
  at: string;
  /** What happens when the deadline passes without an answer: `"fail"`, `"remind"`, or `"fallback"`. */
  onTimeout: string;
}

export interface DecisionDto {
  answer: DecisionAnswerDto;
  answered?: null | DecisionAnsweredDto;
  /** @format date-time */
  askedAt: string;
  assignee?: null | DecisionAssigneeDto;
  bulk: boolean;
  /**
   * Why a `closed` decision can no longer be answered: `expired`,
   * `abandoned` or `instance_terminated`. Absent unless closed.
   */
  closureReason?: string | null;
  deadline?: null | DecisionDeadlineDto;
  factValues: Partial<Record<string, any>>;
  facts: DecisionFactDto[];
  id: string;
  question: string;
  questionKey: string;
  requestId: string;
  runId: string;
  /** The run's label, which with the correlation facts says which record this is about. */
  runLabel?: string | null;
  spaceId: string;
  spacePath: string;
  status: string;
  warning?: string | null;
  why?: string | null;
  workflowId: string;
  workflowName: string;
}

export interface DecisionFactDto {
  label: string;
  value: string;
}

export interface DecisionFactSchemaDto {
  key: string;
  label: string;
  type: string;
}

export interface DecisionQuestionDto {
  answers: DecisionAnswerOptionDto[];
  canEdit: boolean;
  facts: DecisionFactSchemaDto[];
  key: string;
  /** @format date-time */
  oldestAt: string;
  /** @format int64 */
  open: number;
  question: string;
  spacePath: string;
  workflowId: string;
  workflowName: string;
}

export interface DecisionQuestionsResponseDto {
  items: DecisionQuestionDto[];
}

export interface DecisionsResponseDto {
  counts: InboxCountsDto;
  items: DecisionDto[];
}

/** Response for delete operation */
export interface DeleteConnectionResponse {
  message: string;
  success: boolean;
}

export interface Dimension {
  id: string;
  key: string;
  name: string;
  noneLabel: string;
  noun: string;
  /** @format int32 */
  position: number;
}

/** Read-only in-memory blob fixture supplied to a dry run. */
export interface DryRunBlobFixtureDto {
  contentBase64?: string | null;
  contentText?: string | null;
  contentType?: string;
  filename?: string | null;
  sha256?: string | null;
  /**
   * @format int64
   * @min 0
   */
  sizeBytes?: number | null;
}

/** Which workflow a dry run is of: a stored version, or source given inline. */
export interface DryRunPrepareRequest {
  /** Source given inline, instead of a stored workflow. */
  source?: string | null;
  /**
   * Its version (default: the latest).
   * @format int32
   */
  version?: number | null;
  /** A stored workflow. */
  workflowId?: string | null;
}

/** A dry run of a workflow. */
export interface DryRunRequest {
  /** Optional read-only in-memory blob fixtures keyed by `blob_id`. */
  blobFixtures?: Partial<Record<string, DryRunBlobFixtureDto>>;
  /**
   * What `wf/now` returns (epoch ms; default: now).
   * @format int64
   * @min 0
   */
  clock?: number | null;
  /** The run's `data`. */
  data?: any;
  /**
   * Effect key → mock: a fixed JSON value, or
   * `{"error": {"code", "message", "retryable"?}}`. A function mock
   * (`{"fn": …}`) is refused.
   */
  mocks?: object;
  /**
   * Workflow source given inline, which is dry-run as given (and then
   * `workflowId` and `version` are not read). Without it, the stored
   * version is dry-run: from the artifact a run of it would run, where
   * the engine has compiled one, or compiled for the dry run.
   */
  source?: string | null;
  /** The run's initial `:state`. */
  state?: Partial<Record<string, any>>;
  /**
   * Timeout in seconds (clamped as the REPL's is).
   * @format int64
   * @min 0
   */
  timeoutSecs?: number | null;
  /** Effects no mock answers. */
  unmocked?: Unmocked;
  /** The run's `:variables`. */
  variables?: Partial<Record<string, any>>;
  /**
   * Its version (default: the latest).
   * @format int32
   */
  version?: number | null;
  /** A stored workflow (or give `source`). */
  workflowId?: string | null;
}

/** How a dry run ended. */
export interface DryRunResponse {
  /**
   * The clock the run used (what `wf/now` returned).
   * @format int64
   * @min 0
   */
  clock: number;
  /** @format double */
  compileMs: number;
  error?: any;
  /** @format double */
  execMs: number;
  output?: any;
  /** `completed` or `failed`. */
  status: string;
  trace: DryRunTraceEntry[];
  warnings?: string[];
}

/** One effect as the dry run answered it. */
export interface DryRunTraceEntry {
  input: any;
  inputCheck?: string[];
  /**
   * @format int64
   * @min 0
   */
  iteration?: number | null;
  key: string;
  kind: string;
  /** @min 0 */
  line?: number | null;
  /**
   * `value`, `error`, `synthesized`, `real` or `timeout`; `skipped` for a
   * delay, `journal` for a journal value.
   */
  mocked: string;
  output?: any;
  outputCheck?: string[];
}

/** Named option with optional effect description for an enum/boolean schema field. */
export interface EnumOption {
  /** Optional description / side-effect hint shown beneath the label. */
  description?: string | null;
  /** Human-readable display label shown on decision/form option cards. */
  label: string;
  /** Raw enum/boolean value matching an entry in `SchemaField.enum_values` (or boolean). */
  value: any;
}

/** Standard error response used across all endpoints */
export interface ErrorResponse {
  code: string;
  error: string;
  message?: string | null;
  success: boolean;
}

export interface ExecuteWorkflowRequest {
  /**
   * When true, enables debug mode: execution pauses at steps with breakpoints.
   * Use the resume endpoint to continue execution to the next breakpoint.
   */
  debug?: boolean | null;
  inputs: any;
  /**
   * Optional within-tenant permission set narrowing what this run (and any
   * children it starts) may reach.
   */
  permissions?: object | null;
  /** Immutable optional execution reference, validated at start. */
  runLabel?: string | null;
}

export interface ExecuteWorkflowResponse {
  instanceId: string;
  status: string;
}

export interface ExecutionSummary {
  /**
   * Exact 8-key UI `RunStatus` breakdown (`running`, `paused`, `suspended`,
   * `failed`, `completed`, `cancelled`, `retrying`, `sample`).
   */
  byDisplayStatus: Partial<Record<string, number>>;
  /**
   * Counts by displayed status. Filter aliases (compiling/timeout) are not
   * counted twice: their rows display as queued/failed in execution lists.
   */
  counts: Partial<Record<string, number>>;
  /** @format int64 */
  total: number;
}

/** Non-status predicates for status totals. Counts deliberately ignore pagination. */
export interface ExecutionSummaryRequest {
  /** @format date-time */
  completedFrom?: string | null;
  /** @format date-time */
  completedTo?: string | null;
  /** @format date-time */
  createdFrom?: string | null;
  /** @format date-time */
  createdTo?: string | null;
  cut?: string | null;
  /** A dimension branch cut within `handoffFromSpaceId`. */
  handoffCut?: string | null;
  /**
   * Only the runs this space's workflows handed to another space, as for
   * the listing: the totals of the runs `handoffFromSpaceId` lists.
   */
  handoffFromSpaceId?: string | null;
  parentInstanceId?: string | null;
  range?: null | RunRange;
  runLabel?: string | null;
  search?: string | null;
  spaceId?: string | null;
  workflowId?: string | null;
}

export interface ExecutionSummaryResponse {
  data: ExecutionSummary;
  success: boolean;
}

/**
 * API-compatible field type info.
 * Describes the type of a field, including nested structures.
 */
export interface FieldTypeInfo {
  /**
   * At a schema's root only: the object types its `typeRef`s name, each
   * with its fields (themselves referring to others by `typeRef`).
   */
  definitions?: Partial<Record<string, FieldTypeInfo>> | null;
  description?: string | null;
  displayName?: string | null;
  /**
   * Sidecar meta.json carries this; legacy registry populates it server-side
   * from `OutputTypeMeta`. Either way, the round-trip via serde is symmetric.
   */
  fields?: OutputField[] | null;
  format?: string | null;
  /** For array types, describes the item type */
  items?: null | FieldTypeInfo;
  /** Whether this field can be null */
  nullable?: boolean;
  type: string;
  /**
   * The named object type this is. Without `fields`, its fields are those
   * of `definitions[typeRef]` at the schema's root (see
   * [`FieldTypeInfo::expanded`]); a capability's output defines each object
   * type once there instead of inlining it wherever it is used.
   */
  typeRef?: string | null;
}

export interface FormConditions {
  enabled?: null | ConditionExpression;
  required?: null | ConditionExpression;
  visible?: null | ConditionExpression;
}

export interface FormControl {
  kind: ControlKind;
  /** Sibling fields whose values affect `option_resolver` results. */
  optionDependencies?: string[];
  /**
   * Domain-owned key used to resolve dynamic choices. The shared engine
   * deliberately does not interpret the key or define a query language.
   */
  optionResolver?: string | null;
  options?: FormOption[];
}

export interface FormDefinition {
  allowUnknownFields?: boolean;
  fields?: Partial<Record<string, FormField>>;
  /**
   * @format int32
   * @min 0
   */
  schemaVersion?: number;
  sections?: FormSection[];
}

export type FormField = SchemaField & {
  access?: FieldAccessMode;
  conditions?: FormConditions;
  control?: null | FormControl;
  secret?: boolean;
  section?: string | null;
  /**
   * One plain sentence for a person filling the field in. The schema's
   * `description` stays what AI agents read; show it where this is absent.
   */
  summary?: string | null;
};

export interface FormOption {
  label: string;
  value: any;
}

export interface FormSection {
  advanced?: boolean;
  conditions?: FormConditions;
  description?: string | null;
  id: string;
  label: string;
  /** @format int32 */
  order?: number;
}

/** Response for get dependencies endpoint */
export interface GetDependenciesResponse {
  dependencies: WorkflowDependency[];
  success: boolean;
}

/** Response for get dependents endpoint */
export interface GetDependentsResponse {
  dependents: WorkflowDependent[];
  success: boolean;
}

export interface GettingStarted {
  dismissed: boolean;
  items: GettingStartedItem[];
}

export interface GettingStartedItem {
  detail?: string | null;
  key: GettingStartedKey;
  state: GettingStartedItemState;
  workflowId?: string | null;
}

export interface GroupRow {
  children: GroupRow[];
  label: string;
  note?: string | null;
  rollup: Rollup;
  value?: null | Space;
}

export interface GroupsResponse {
  dimension: Dimension;
  rows: GroupRow[];
}

export interface Handoff {
  /** @format int64 */
  countToday: number;
  toSpaceId: string;
  toSpaceName: string;
  workflowId: string;
  workflowName: string;
}

export interface HealthResponse {
  commit: string;
  status: string;
  version: string;
}

/**
 * An immediate (literal) value.
 *
 * For non-string types (number, boolean, object, array), the type is unambiguous.
 * For strings, this is always treated as a literal string, never as a reference.
 *
 * Example: `{ "valueType": "immediate", "value": "Hello World" }`
 */
export interface ImmediateValue {
  /**
   * The literal value (string, number, boolean, object, or array).
   *
   * In an Agent `inputMapping`, `{valueType: "reference", ...}`
   * envelopes nested inside the value are resolved before the call: that
   * is how a condition held in an immediate (an Object Model query) reads
   * workflow data. Every other mapping passes the value on literally
   * (W090 flags a nested reference there).
   */
  value: any;
}

export interface InboxCountsDto {
  /**
   * Every open decision in the workspace.
   * @format int64
   */
  all?: number;
  /** @format int64 */
  me: number;
  /** @format int64 */
  team: number;
}

export interface InputSubmissionErrorResponse {
  /** Stable machine-readable reasons for managed submission failures. */
  code: InputSubmissionCode;
  data?: any;
  /** Stable machine-readable reasons for managed submission failures. */
  error: InputSubmissionCode;
  message: string;
  success: boolean;
}

export interface InstanceCommandOutcomeDto {
  outcome: InstanceCommandEffect;
}

export interface InstanceInputs {
  data?: any;
  variables?: any;
}

/**
 * An open invitation. `link` is its accept link, answered only when it is made: only the
 * token's hash is kept.
 */
export interface Invitation {
  email: string;
  /** Whether it was sent by email (only when it is made). */
  emailed?: boolean | null;
  expiresAt: string;
  id: string;
  invitedAt: string;
  invitedBy?: string | null;
  /** Who invited, by the name (or else the email) their member record holds. */
  invitedByName?: string | null;
  link?: string | null;
  role: MemberRole;
  spaceId?: string | null;
}

export interface InviteRequest {
  emails?: string[];
  role?: string;
  spaceId?: string | null;
}

export interface InviteResponse {
  invitations: Invitation[];
  skipped: SkippedInvite[];
}

/** Invocation trigger model */
export interface InvocationTrigger {
  /**
   * Whether the trigger is currently active
   * @example true
   */
  active: boolean;
  /**
   * Where a request start is sent (HTTP triggers only): an absolute URL on
   * the API's public origin. Derived when the trigger is answered, never
   * stored.
   */
  address?: string | null;
  app?: string | null;
  /** Trigger-specific configuration in JSON format */
  configuration?: object | null;
  /**
   * Timestamp when the trigger was created
   * @example "2025-01-15T10:30:00Z"
   */
  created_at: string;
  /** User ID of the caller who created this trigger (for `Own`-scoped authorization). */
  created_by?: string | null;
  /**
   * Unique identifier for the invocation trigger (auto-generated)
   * @example "550e8400-e29b-41d4-a716-446655440000"
   */
  id: string;
  /**
   * Timestamp of the last trigger execution (system-managed)
   * @example "2025-01-15T12:00:00Z"
   */
  last_run?: string | null;
  name?: string | null;
  received_via?: string | null;
  /**
   * Remote tenant identifier for external system triggers
   * @example "remote-tenant-789"
   */
  remote_tenant_id?: string | null;
  sample_payload?: object | null;
  sample_status?: string | null;
  /**
   * Whether only a single instance of this trigger should run at a time
   * @example false
   */
  single_instance: boolean;
  space_id?: string | null;
  start_source?: string | null;
  suggestion_id?: string | null;
  tags?: string[];
  /**
   * Tenant identifier for multi-tenancy support
   * @example "tenant-123"
   */
  tenant_id?: string | null;
  /** Type of trigger */
  trigger_type: TriggerType;
  /**
   * Timestamp when the trigger was last updated
   * @example "2025-01-15T10:30:00Z"
   */
  updated_at: string;
  /**
   * Reference to the workflow to be invoked (`None` for pending start triggers).
   * @example "workflow-456"
   */
  workflow_id?: string | null;
}

/** R2/R3 request to issue a pending start before a workflow exists (`POST /api/runtime/triggers`). */
export interface IssueStartRequest {
  app?: string | null;
  name?: string | null;
  source: string;
  spaceId?: string | null;
  suggestionId?: string | null;
  tags?: string[] | null;
}

/** API-compatible known error info */
export interface KnownErrorInfo {
  /** Context attributes included with this error */
  attributes?: string[];
  /** Machine-readable error code (e.g., "HTTP_TIMEOUT") */
  code: string;
  /** Human-readable description of when this error occurs */
  description: string;
  /** Error kind: "transient" or "permanent" */
  kind: string;
}

export interface LastRunSummary {
  at: string;
  id: string;
  status: string;
}

export interface LegacyWorkflowInstanceDto {
  completedAt?: string | null;
  created: string;
  error?: string | null;
  errorSummary?: null | OperationErrorSummary;
  /** @format double */
  executionDurationSeconds?: number | null;
  executionPhase?: null | ExecutionPhase;
  guestOutput?: string | null;
  hasPendingInput?: boolean;
  id: string;
  inputs: InstanceInputs;
  /** @format double */
  maxMemoryMb?: number | null;
  outputs?: any;
  parentInstanceId?: string | null;
  permissions?: object | null;
  /** @format double */
  processingOverheadSeconds?: number | null;
  /** @format double */
  queueDurationSeconds?: number | null;
  runLabel?: string | null;
  state?: any;
  stateUpdatedAt?: string | null;
  /** Legacy execution status (`queued`, `compiling`, `running`, `suspended`, `completed`, `failed`, `timeout`, `cancelled`) */
  status: ExecutionStatus;
  steps?: WorkflowStepDto[];
  suspensionReason?: null | SuspensionReason;
  tags?: string[];
  terminationType?: null | TerminationType;
  updated: string;
  /** @format int32 */
  usedVersion: number;
  waitingFor?: object | null;
  workflowId: string;
  workflowName?: string | null;
}

/**
 * What `GET /api/runtime/agents` answers: the full list without `q`,
 * `limit` and `cursor`, a page with any of them.
 */
export type ListAgentsAnswer = AgentsPage | ListAgentsResponse;

/** Response for listing all agents */
export interface ListAgentsResponse {
  agents: AgentSummary[];
}

/** Response for listing all executions */
export interface ListAllExecutionsResponse {
  data: PageWorkflowInstanceHistoryDto;
  success: boolean;
}

export interface ListCheckpointsQuery {
  /** @format int32 */
  page?: number | null;
  /** @format int32 */
  size?: number | null;
}

export interface ListCheckpointsResponse {
  checkpoints: CheckpointMetadataDto[];
  instanceId: string;
  /** @format int32 */
  page: number;
  /** @format int32 */
  size: number;
  success: boolean;
  /** @min 0 */
  totalCount: number;
  /** @format int32 */
  totalPages: number;
}

/** Response for listing all connection auth types */
export interface ListConnectionAuthTypesResponse {
  authTypes: ConnectionAuthTypeDto[];
  /** @min 0 */
  count: number;
  success: boolean;
}

/** Response for listing all connection categories */
export interface ListConnectionCategoriesResponse {
  categories: ConnectionCategoryDto[];
  /** @min 0 */
  count: number;
  success: boolean;
}

/** Response for listing all connection types */
export interface ListConnectionTypesResponse {
  connectionTypes: ConnectionTypeDto[];
  /** @min 0 */
  count: number;
  success: boolean;
}

/** Response for listing connections */
export interface ListConnectionsResponse {
  connections: ConnectionDto[];
  /** @min 0 */
  count: number;
  success: boolean;
}

export interface LlmModelInfo {
  inputModalities?: string[] | null;
  lifecycleStatus?: string | null;
  modelId: string;
  modelName: string;
  outputModalities?: string[] | null;
  provider: string;
  recommendedForAiAgent: boolean;
  supportsConverse?: boolean | null;
  supportsStructuredOutput?: boolean | null;
  supportsSystemPrompt?: boolean | null;
  supportsToolUse?: boolean | null;
  verified?: boolean | null;
}

export interface LlmModelsCatalogResponse {
  generatedAt?: string | null;
  models: LlmModelInfo[];
  region?: string | null;
  source: string;
}

export interface LlmModelsErrorResponse {
  error: string;
  models: LlmModelInfo[];
}

/** Reference to data at a path (e.g., "data.user.name", "variables.count") */
export type MappingValue =
  | (ReferenceValue & {
      valueType: "reference";
    })
  | (ImmediateValue & {
      valueType: "immediate";
    });

export interface MeResponse {
  auth_provider: string;
  email?: string | null;
  invitations_supported: boolean;
  name?: string | null;
  org_id: string;
  permissions: Partial<Record<string, string>>;
  role?: string | null;
  scope: string;
  user_id: string;
}

export interface Member {
  email: string;
  id: string;
  joinedAt: string;
  name?: string | null;
  role: MemberRole;
  you: boolean;
}

/** Per-model token and cost breakdown. */
export type ModelUsageBreakdownDto = TokenUsageTotalsDto & {
  model: string;
};

/** A tenant the caller belongs to, as the tenant picker shows it. */
export interface MyTenant {
  id: string;
  name?: string | null;
  role: MemberRole;
}

export interface MyTenantsResponse {
  tenants: MyTenant[];
}

/** A step the target reaches that needs a decision. */
export interface NeededDecision {
  /** The capability it calls (`agent/capability`). */
  capability: string;
  /** What may be decided. */
  choices: DecisionChoice[];
  /** What it would be given. */
  input: any;
  /** Its record key: what a decision names it by. */
  key: string;
  /**
   * Records of the run the target no longer reads that this step could
   * take (the same effect): most often the same step renamed. A `map`
   * decision names one by its `key`.
   */
  mapFrom?: OrphanedRecord[];
  /** The id of the step. */
  stepId: string;
  /**
   * The step's name in the target version, as the run's step view shows
   * it: its id where the compiler gives it no other.
   */
  stepName?: string | null;
}

/** Visual note/annotation for workflow canvas */
export interface Note {
  /** Note text content */
  content: string;
  /** Unique identifier (UUID, client-generated or server-generated if missing) */
  id: string;
  /** Additional flexible metadata (color, fontSize, etc.) */
  metadata?: any;
  /** Optional user ID who created the note */
  userId?: string | null;
  /**
   * X coordinate for visual positioning
   * @format double
   */
  x: number;
  /**
   * Y coordinate for visual positioning
   * @format double
   */
  y: number;
}

/** A platform app as a tenant's connection form shows it. No secrets. */
export interface OAuthAppSummary {
  displayName: string;
  id: string;
  integrationId: string;
  requiredScopes: string;
  scopes: string;
}

export interface OAuthAuthorizeResponse {
  authorizationUrl: string;
  /**
   * The redirect URI the provider will send the user to: the one to
   * register with the provider for this connection.
   */
  redirectUri: string;
  success: boolean;
}

/** OAuth2 configuration for a connection type (authorization code flow) */
export interface OAuthConfigDto {
  /** Provider's authorization endpoint */
  authUrl: string;
  /** Space-separated default scopes */
  defaultScopes: string;
  /** Provider's token endpoint */
  tokenUrl: string;
}

export interface OAuthLinkResponse {
  /** The link to hand the person who is to authorize at the provider. */
  authorizationUrl: string;
  /** After this the link no longer works. */
  expiresAt: string;
  redirectUri: string;
  success: boolean;
}

/**
 * Which pending authorization a confirmation or rejection is for: the `id`
 * `GET .../oauth/pending` showed.
 */
export interface OAuthPendingDecision {
  pendingId: string;
}

export interface OAuthPendingResponse {
  /** The authorization waiting for confirmation, if any. */
  pending?: null | PendingConfirmation;
  success: boolean;
}

export interface OperationDisplayFormat {
  /**
   * @format int32
   * @min 0
   */
  decimals?: number | null;
  kind?: null | OperationDisplayKind;
  prefix?: string | null;
  suffix?: string | null;
}

export interface OperationErrorSummary {
  category?: string | null;
  code?: string | null;
  message: string;
  retryable?: boolean | null;
  severity?: string | null;
}

export interface OperationProcess {
  name: string;
  stateSchema: any;
  workflowId: string;
}

export interface OperationQueue {
  actionKey: string;
  /** @format int64 */
  count: number;
  name: string;
  /** Current version metadata for display. Answer forms always use request schemas. */
  stateSchema: any;
  workflowId: string;
  workflowName: string;
}

export interface OperationRequest {
  actionKey: string;
  context: any;
  /** @format date-time */
  deadline?: string | null;
  inputSchema?: any;
  instanceId: string;
  label: string;
  message?: string | null;
  requestId: string;
  /** @format date-time */
  requestedAt: string;
  runLabel?: string | null;
  state?: any;
  /** @format int32 */
  usedVersion: number;
  workflowId: string;
}

export interface OperationRequestPage {
  content: OperationRequest[];
  first: boolean;
  last: boolean;
  /** @format int32 */
  number: number;
  /** @min 0 */
  numberOfElements: number;
  /** @format int32 */
  size: number;
  /** @format int64 */
  totalElements: number;
  /** @format int64 */
  totalPages: number;
}

export interface OperationViewAnswers {
  bulk?: boolean;
  inline?: string | null;
}

/** Generic presentation choices. No domain-specific types or transformations. */
export interface OperationViewConfig {
  answers?: OperationViewAnswers;
  columns?: string[];
  formats?: Partial<Record<string, OperationDisplayFormat>>;
  labels?: Partial<Record<string, string>>;
  name: string;
  roles?: OperationViewRoles;
  sort?: null | StateSortDto;
  where?: OperationViewFilter;
  workflow: string;
}

export interface OperationViewFilter {
  openRequest?: string | null;
  state?: StateFilterDto[];
  status?: string | null;
}

export interface OperationViewRoles {
  due?: string | null;
  key?: string | null;
  stage?: string | null;
}

export interface OperationsQueuesQuery {
  for?: string | null;
}

export interface OrganisationSuggestion {
  dimensions: SuggestedDimension[];
  note?: string | null;
  structure: Structure;
}

/**
 * A record of the run the target did not read where the run's own version
 * did: what it recorded is left behind.
 */
export interface OrphanedRecord {
  /** The effect the record says it is of. */
  effect?: string | null;
  /** Its key: opaque, an identifier only. */
  key: string;
  /** The id of the step that made it, in the version the run is on. */
  stepId?: string | null;
  /**
   * That step's name, as the run's step view shows it: its id where the
   * compiler gives it no other.
   */
  stepName?: string | null;
  /**
   * The version the run is on, whose step made it.
   * @format int32
   */
  version: number;
}

/**
 * API-compatible output field info.
 * Describes an output field with type information.
 */
export interface OutputField {
  description?: string | null;
  displayName?: string | null;
  example?: any;
  /** For nested object types, the fields of the nested object */
  fields?: OutputField[] | null;
  format?: string | null;
  /** For array types, describes the item type */
  items?: null | FieldTypeInfo;
  name: string;
  /** Whether this field can be null */
  nullable?: boolean;
  type: string;
  /**
   * The named object type this field holds; without `fields`, its fields
   * are those of `definitions[typeRef]` at the schema's root.
   */
  typeRef?: string | null;
}

export type OwnerRef =
  | {
      id: string;
      kind: "person";
      name: string;
    }
  | {
      id: string;
      kind: "team";
      name: string;
    };

/** Paginated response for workflow listings (matches Spring Boot Page format) */
export interface PageWorkflowDto {
  content: WorkflowDto[];
  first: boolean;
  last: boolean;
  /**
   * Current page number (0-based)
   * @format int32
   */
  number: number;
  /** @format int32 */
  numberOfElements: number;
  /** @format int32 */
  size: number;
  /** @format int64 */
  totalElements: number;
  /** @format int32 */
  totalPages: number;
}

export interface PageWorkflowInstanceHistoryDto {
  content: LegacyWorkflowInstanceDto[];
  first: boolean;
  last: boolean;
  /** @format int32 */
  number: number;
  /** @format int32 */
  numberOfElements: number;
  /** @format int32 */
  size: number;
  /** @format int64 */
  totalElements: number;
  /** @format int32 */
  totalPages: number;
}

/** What would wake a replay that parked. */
export type ParkedOn =
  | {
      /**
       * When.
       * @format date-time
       */
      at: string;
      kind: "at";
    }
  | {
      kind: "signal";
      /** The wait's id. */
      signalId: string;
    }
  | {
      /** The run waited on. */
      instanceId: string;
      kind: "instances";
    }
  | {
      kind: "resume";
    }
  | {
      /** The record key the call's outcome is kept under. */
      key: string;
      kind: "call";
    };

/** What a pending connection shows whoever is to confirm it. No secrets. */
export interface PendingConfirmation {
  /** The provider account connected, when the provider says which. */
  account?: any;
  /** When the provider sent the user back. */
  authorizedAt?: string | null;
  /**
   * Names this authorization: confirming or rejecting it names it, so a
   * later flow that replaced it is never confirmed unseen.
   */
  id: string;
  /** After this, the connection can no longer be confirmed. */
  pendingUntil: string;
  /** Who started the flow (`channel:id`). */
  startedBy: string;
}

export interface PendingInputPage {
  /** @min 0 */
  count: number;
  instanceId: string;
  pendingInputs: PendingInputResponse[];
}

export interface PendingInputResponse {
  /** The queue a wait step's `action.key` names, when it gives one. */
  actionKey?: string | null;
  /**
   * @format int64
   * @min 0
   */
  callNumber?: number | null;
  /**
   * What the wait step's `action.context` says for whoever answers it,
   * such as the tool a builder proposes.
   */
  context?: any;
  /**
   * @format int64
   * @min 0
   */
  iteration?: number | null;
  message: string;
  requestId: string;
  /** @format date-time */
  requestedAt: string;
  responseSchema?: any;
  /** Diagnostic wait address; submissions use `request_id`. */
  signalId: string;
  toolName?: string | null;
}

/** R2/R3 pending start response (`POST/GET /api/runtime/triggers/{id}`, `POST /sample`). */
export interface PendingStart {
  app?: string | null;
  configuration?: object | null;
  createdAt: string;
  heading: string;
  id: string;
  name: string;
  payload?: object | null;
  receivedVia?: string | null;
  secondaryAction?: string | null;
  source: string;
  spaceId: string;
  status: string;
  suggestionId?: string | null;
  tags?: string[];
  updatedAt: string;
  value: string;
  valueAction?: string | null;
  waitingLine: string;
}

export interface People {
  authMode?: string;
  invitations: Invitation[];
  invitationsSupported?: boolean;
  members: Member[];
}

/** Aggregated rate limit stats for a time period */
export interface PeriodStatsDto {
  /** The interval used for aggregation */
  interval: string;
  /**
   * Number of rate-limited events
   * @format int64
   */
  rateLimitedCount: number;
  /**
   * Percentage of requests that were rate-limited
   * @format double
   */
  rateLimitedPercent: number;
  /**
   * Number of retry events
   * @format int64
   */
  retryCount: number;
  /**
   * Total requests in the period
   * @format int64
   */
  totalRequests: number;
}

export interface PermissionsMatrixResponse {
  permissions: Partial<Record<string, Partial<Record<string, string>>>>;
  roles: string[];
  /**
   * @format int32
   * @min 0
   */
  version: number;
}

/** Plain JSON error body for `/api/runtime/people*` routes. */
export interface PlainErrorResponse {
  code: string;
  error: string;
  message: string;
}

/** Read-only list of configured platform OAuth apps allowed for this workspace (no secrets). */
export interface PlatformOAuthAppsResponse {
  apps: OAuthAppSummary[];
  managedBy: string;
}

/** Where one replay ended. */
export interface Position {
  /** How it ended. */
  ended: ReplayEnd;
  /** The error it failed with. */
  error?: any;
  /** The waits for signals it made that the run had not. */
  newWaits?: string[];
  /** The steps it started. */
  steps?: string[];
  /** What would wake it, in a stable order. */
  wakes: ParkedOn[];
}

/**
 * Published workflow-agent registration metadata attached to workflows when
 * currently staged as a callable agent.
 */
export interface PublishedWorkflowAgentDto {
  slug: string;
  /**
   * @format int32
   * @min 0
   */
  version: number;
}

/**
 * Body of `POST /api/runtime/executions/query`: the listing filters of
 * `GET /api/runtime/executions`, plus filters on published state. Returns
 * executions, optionally projecting selected state fields.
 */
export interface QueryExecutionsRequest {
  /** @format date-time */
  completedFrom?: string | null;
  /** @format date-time */
  completedTo?: string | null;
  /** @format date-time */
  createdFrom?: string | null;
  /** @format date-time */
  createdTo?: string | null;
  cut?: string | null;
  /** A dimension branch cut within `handoffFromSpaceId`. */
  handoffCut?: string | null;
  /**
   * Only the runs this space's workflows handed to another space, as for
   * the GET listing.
   */
  handoffFromSpaceId?: string | null;
  /**
   * Page number (0-based, default 0).
   * @format int32
   */
  page?: number | null;
  parentInstanceId?: string | null;
  runLabel?: string | null;
  search?: string | null;
  /**
   * Page size (default 20, max 100).
   * @format int32
   */
  size?: number | null;
  sortBy?: string | null;
  sortOrder?: string | null;
  spaceId?: string | null;
  /** All must hold; a run without the field does not match. At most 16. */
  state?: StateFilterDto[];
  /** Explicit top-level state projection (maximum 32); omitted returns no state. */
  stateFields?: string[];
  /** Optional typed state ordering, with missing values last. */
  stateSort?: null | StateSortDto;
  /** Comma-separated statuses, as for the GET listing. */
  status?: string | null;
  workflowId?: string | null;
}

export interface QueryOperationRequests {
  actionKey?: string | null;
  filters?: Partial<Record<string, any>>;
  for?: string | null;
  query?: null | QueryExecutionsRequest;
  question?: string | null;
  sort?: string | null;
  status?: string | null;
  workflowId?: string | null;
}

/** Rate limit configuration stored in PostgreSQL */
export interface RateLimitConfigDto {
  /**
   * Maximum token capacity (burst size)
   * @format int32
   * @min 0
   */
  burstSize: number;
  /**
   * Maximum retry attempts
   * @format int32
   * @min 0
   */
  maxRetries: number;
  /**
   * Maximum cumulative wait time in milliseconds
   * @format int64
   * @min 0
   */
  maxWaitMs: number;
  /**
   * Requests allowed per second (refill rate)
   * @format int32
   * @min 0
   */
  requestsPerSecond: number;
  /** Whether to automatically retry when rate limited */
  retryOnLimit: boolean;
}

export interface ReadinessResponse {
  detail?: string | null;
  reason?: string | null;
  status: string;
}

/**
 * A reference to data at a specific path.
 *
 * Paths use dot notation: "data.user.name", "steps.step1.outputs.items", "variables.counter"
 *
 * Available root contexts:
 * - `data` - Current iteration data (in Split) or workflow input data
 * - `variables` - Workflow variables (user-defined + built-in)
 * - `steps.<stepId>.outputs` - Outputs from a previous step
 * - `workflow.inputs` - Original workflow inputs
 *
 * Built-in variables (available in all steps, including subgraphs):
 * - `variables._workflow_id` - The workflow's id (the same for every execution)
 * - `variables._instance_id` - Execution instance UUID (unique per execution)
 * - `variables._tenant_id` - Tenant identifier
 *
 * Example: `{ "valueType": "reference", "value": "data.user.name" }`
 * With type hint: `{ "valueType": "reference", "value": "steps.http.outputs.body.count", "type": "integer" }`
 */
export interface ReferenceValue {
  /**
   * Default value to use when the reference path is null/absent, when its
   * shape does not match, or when a `type` hint cannot coerce the resolved
   * value. This allows graceful handling of optional or malformed fields
   * while providing an explicit fallback. The default is itself coerced
   * through the `type` hint.
   */
  default?: any;
  /**
   * Expected type hint for the referenced value.
   * Used when the source type is unknown (e.g., HTTP response body).
   * If omitted, the value is passed through as-is (typically as JSON).
   *
   * The hint must be a known [`ValueType`] — an unrecognized name is rejected
   * when the workflow is parsed. At runtime an `integer`/`number` hint coerces
   * the resolved value; a `null` passes through, but a present value that
   * cannot be parsed as the requested type fails the step rather than
   * silently becoming `0`. Declare a `default` to supply an explicit fallback
   * for such values.
   */
  type?: null | ValueType;
  /** Path to the data using dot notation (e.g., "data.user.name") */
  value: string;
}

/** Records of one workflow to remove. */
export interface RemoveRecordsRequest {
  /** The run labels whose records to remove: 1 to 1,000. */
  labels: string[];
  /**
   * Also delete the runs that made the records as each ends, instead of
   * keeping them until retention.
   */
  purge?: boolean;
  /** The workflow, by id or slug. */
  workflow: string;
}

/** OpenAPI-typed projection of [`runtara_environment::record_removal::RemoveRecordsResult`]. */
export interface RemoveRecordsResultDto {
  removed: RemovedRecordDto[];
}

/** OpenAPI-typed projection of [`runtara_environment::record_removal::RemovedRecord`]. */
export interface RemovedRecordDto {
  /** @format int64 */
  draining: number;
  /** @format int32 */
  generation: number;
  label: string;
}

/** A local binding produced by `(def name expr)`. */
export interface ReplBindingUpdate {
  name: string;
  value: any;
}

/** Request payload for `POST /api/runtime/repl/eval`. */
export interface ReplEvalRequest {
  /** Current `data` input payload (JSON value). */
  data?: any;
  /** File-local pure `(defn- ...)` helpers accumulated in the session. */
  helpers?: string[];
  /** Bound session locals from prior `(def name expr)` statements. */
  locals?: Partial<Record<string, any>>;
  /**
   * Optional within-tenant permission set narrowing what this REPL launch
   * may reach.
   */
  permissions?: object | null;
  /**
   * Active session `:require` specs (`runtara.core :as wf` and `runtara.string :as str`
   * are pre-bound automatically).
   */
  requires?: object[];
  /**
   * Runtara Lisp expression, `(def name expr)`, `(defn- helper [...] ...)`,
   * or full `(ns ...)` workflow source to evaluate inside the WASM sandbox.
   */
  source: string;
  /** Current persistent session `:state` map (`wf/get-state` / `wf/set-state`). */
  state?: Partial<Record<string, any>>;
  /** Optional explicit `:state` schema types; omitted keys are inferred. */
  stateSchema?: Partial<Record<string, string>>;
  /**
   * Optional timeout override in seconds (clamped to server REPL ceiling).
   * @format int64
   * @min 0
   */
  timeoutSecs?: number | null;
  /**
   * When true, returns the step events the eval reported
   * (`step_debug_start` / `step_debug_end`) as `trace`.
   */
  trace?: boolean;
  /** Current `:variables` map (JSON values). */
  variables?: Partial<Record<string, any>>;
}

/** Response payload for `POST /api/runtime/repl/eval`. */
export interface ReplEvalResponse {
  binding?: null | ReplBindingUpdate;
  /** @format double */
  compileMs: number;
  diagnostics?: object[];
  error?: string | null;
  /** @format double */
  execMs: number;
  helperAdded?: string | null;
  state?: Partial<Record<string, any>> | null;
  success: boolean;
  trace?: ReplTraceEvent[];
  value?: any;
}

/** A step-level trace event the compiled WASM guest reported (returned when `trace` is set). */
export interface ReplTraceEvent {
  kind: string;
  payload: any;
}

export interface ReplayInstanceResponse {
  instanceId: string;
  status: string;
  /** @format int32 */
  version: number;
  workflowId: string;
}

/** Request body for `POST /api/runtime/workflows/instances/{instanceId}/retry`. */
export interface RetryInstanceRequest {
  /**
   * 1-based step number (from `GET .../steps`) from which to resume execution.
   * @format int32
   */
  fromStep: number;
}

export interface RevokeUserKeysResponse {
  /** @min 0 */
  revoked: number;
}

export interface Rollup {
  /** @format int64 */
  connections: number;
  /** @format int64 */
  failing: number;
  /**
   * The start of the day `handoffsToday` counts, in the workspace's time
   * zone. Pass it as `createdFrom`, with `handoffFromSpaceId` (and
   * `handoffCut`), to list the runs counted.
   * @format date-time
   */
  handoffsSince?: string | null;
  /**
   * Runs this scope's workflows handed to another space today: runs
   * started by a run of one of its workflows whose own workflow is in a
   * different space from that parent's (a sub-space counts). Only runs that
   * launched; a call of another workflow within a run is no hand-off.
   * @format int64
   */
  handoffsToday: number;
  handsWorkTo: Handoff[];
  /** @format int64 */
  running: number;
  /** @format int64 */
  runsToday: number;
  scope: Scope;
  series24h: number[];
  /** @format int64 */
  spaces: number;
  status: StatusLabel;
  /** @format int64 */
  waiting: number;
  /** @format int64 */
  workflows: number;
}

export interface RollupResponse {
  children: SpaceRow[];
  self: Rollup;
}

/** A query over one workflow's runs. */
export interface RunQueryRequest {
  /**
   * What to read: `latestPerLabel`, `condition`, `unnest`, `select`,
   * `groupBy`, `aggregates`, `orderBy`, `limit`, `offset`, `count`
   * (`runtara_environment::run_query::RunQuery`).
   */
  query?: object;
  /** The workflow, by id or slug. */
  workflow: string;
}

/** OpenAPI-typed projection of [`RunQueryResult`]. */
export interface RunQueryResultDto {
  columns: string[];
  hasMore: boolean;
  rows: any[][];
  /**
   * @format int64
   * @min 0
   */
  total?: number | null;
}

/** One execution attempt of a step (historical retry attempt or current run). */
export interface RunStepAttempt {
  at: string;
  /** @format int32 */
  attempt: number;
  /** @format date-time */
  completedAt?: string | null;
  /** @format int64 */
  durationMs: number;
  error?: string | null;
  manual: boolean;
  outcome: string;
  /** @format date-time */
  startedAt: string;
  text: string;
  /** @format int64 */
  waitedMsBefore?: number | null;
}

/** Connection metadata associated with a workflow step. */
export interface RunStepConnection {
  id: string;
  title: string;
}

/** Persisted human decision receipt joined onto a `WaitForSignal` step summary (SYN-987). */
export interface RunStepDecision {
  acceptedAt?: string | null;
  answeredBy?: string | null;
  answeredByName?: string | null;
  note?: string | null;
  requestId: string;
  status: string;
  stepId: string;
  value?: any;
}

/** Compact run summary row returned by `GET /api/runtime/executions?view=summary` and `GET /api/runtime/search`. */
export interface RunSummary {
  decisionId?: string | null;
  /** @format int64 */
  durationMs?: number | null;
  id: string;
  runLabel?: string | null;
  spaceId?: string | null;
  spacePath: string;
  /** @format date-time */
  startedAt: string;
  startedBy: string;
  /** The person who asked for the run (their subject), when one did. */
  startedByUser?: string | null;
  /**
   * A run's display status: the engine's status (`running`, `suspended`, `completed`,
   * `failed`, `cancelled`), with `paused`, `retrying` and `sample` telling apart runs
   * the engine counts as one of those.
   */
  status: RunStatus;
  statusText?: string | null;
  /** Why a terminal run ended (e.g. `label_refused` when turned away for its run label). */
  terminationType?: null | TerminationType;
  workflowId: string;
  workflowName: string;
}

/** One move of a run onto another version, as `instance_rebinds` keeps it. */
export interface RunUpgradeRecord {
  /**
   * Who asked for it: the user id of the caller (the same kind of id as
   * a run's `startedByUser`, which a console resolves to a name); none
   * where nobody asked.
   */
  askedBy?: string | null;
  /**
   * When it moved.
   * @format date-time
   */
  at: string;
  /** What was decided for each step, by record key. */
  decisions: Partial<Record<string, UpgradeDecision>>;
  /** The image it left (`<workflow>:<version>…`). */
  fromImageName: string;
  /** The image it moved onto. */
  toImageName: string;
}

export interface SaveOperationView {
  /** Generic presentation choices. No domain-specific types or transformations. */
  configuration: OperationViewConfig;
  /**
   * Required when editing; a stale revision is rejected instead of losing edits.
   * @format int32
   */
  revision?: number | null;
}

export interface SaveSourceRequest {
  /**
   * The version and checksum the caller read. Required once the
   * workflow has a version.
   */
  base?: null | SourceBase;
  /** Validate (and check `base`) without writing. */
  checkOnly?: boolean;
  /** Optional canvas layout sidecar. */
  layoutSidecar?: any;
  /**
   * Optional memory allocation in MiB (`1..=65_536`).
   * @format int32
   * @min 0
   */
  memoryMb?: number | null;
  /** The whole new source. */
  source: string;
}

export interface SavedOperationView {
  /** Generic presentation choices. No domain-specific types or transformations. */
  configuration: OperationViewConfig;
  id: string;
  /** @format int32 */
  revision: number;
  /** @format date-time */
  updatedAt: string;
}

/**
 * A field definition for input/output schemas.
 *
 * Used to define the structure of workflow inputs and outputs.
 * The field name is the key in the HashMap.
 *
 * ## Form rendering extensions
 *
 * The optional fields `label`, `placeholder`, `order`, `format`, `min`, `max`,
 * `pattern`, `properties`, `visible_when`, and `nullable` enable clients to
 * render rich forms from WaitForSignal response schemas. All are
 * backward-compatible — existing schemas without these fields continue to
 * work unchanged.
 */
export interface SchemaField {
  /**
   * Value used when the field is omitted. Workflow start inputs are filled
   * from it before the `required` check, so the run sees it.
   */
  default?: any;
  /** Human-readable description */
  description?: string | null;
  /** Allowed values (enum) */
  enum?: any[] | null;
  /** Optional display labels and descriptions for enum/boolean values. */
  enumOptions?: EnumOption[] | null;
  /** Example value for documentation */
  example?: any;
  /**
   * Display format hint for the field type.
   *
   * For `string` type: `textarea`, `date`, `datetime`, `email`, `url`,
   * `tel`, `color`, `password`, `markdown`.
   * For `number` and `integer` types: `currency` (display as a currency
   * amount).
   * Unknown formats fall back to the default input for the type.
   */
  format?: string | null;
  /**
   * For `type: "connection"` — the integration id the bound connection must
   * belong to (e.g. `hubspot`, `s3`). Drives the connection-picker filter in
   * the editor and tenant-ownership + integration validation at bind time.
   */
  integration?: string | null;
  /** For array types, the type of items in the array */
  items?: null | SchemaField;
  /**
   * Short display label for form rendering.
   * Falls back to the humanized field key name if not provided.
   */
  label?: string | null;
  /**
   * Maximum value (for numbers) or maximum length (for strings).
   * @format double
   */
  max?: number | null;
  /**
   * Minimum value (for numbers) or minimum length (for strings).
   * @format double
   */
  min?: number | null;
  /**
   * Whether the field value may be `null`: input validation accepts an
   * explicit `null` in place of the declared type.
   */
  nullable?: boolean | null;
  /**
   * Sort order for rendering fields in forms.
   * Lower values appear first. Falls back to alphabetical order if not set.
   * @format int32
   */
  order?: number | null;
  /** Regex validation pattern (for string fields). */
  pattern?: string | null;
  /** Placeholder text shown in empty inputs. */
  placeholder?: string | null;
  /**
   * Sub-fields for `type: "object"`.
   * Uses the same flat-map format recursively.
   */
  properties?: Partial<Record<string, SchemaField>> | null;
  /** Whether this field is required */
  required?: boolean;
  /**
   * Require this field when a sibling field matches the condition.
   * Enforced on submitted inputs as well as in schema-driven forms.
   */
  requiredWhen?: null | VisibleWhen;
  /** Field type (string, integer, number, boolean, array, object) */
  type: SchemaFieldType;
  /**
   * Conditional visibility — show this field only when a sibling field
   * matches a specific value.
   */
  visibleWhen?: null | VisibleWhen;
}

export interface Scope {
  cut?: string | null;
  spaceId: string;
}

/** Scope ancestor information in the response */
export interface ScopeAncestorResponse {
  /**
   * When this scope was entered
   * @format date-time
   */
  createdAt: string;
  /**
   * Iteration index for Split/While steps
   * @format int32
   * @min 0
   */
  index?: number | null;
  /** Parent scope ID (null for root scopes) */
  parentScopeId?: string | null;
  /** The scope ID */
  scopeId: string;
  /** Step ID that created this scope */
  stepId: string;
  /** Human-readable step name */
  stepName?: string | null;
  /** Step type (e.g., "Split", "While", "EmbedWorkflow") */
  stepType: string;
}

/** Response wrapper for scope ancestors (used for OpenAPI documentation) */
export interface ScopeAncestorsResponse {
  /** Scope ancestors response data (used for OpenAPI documentation) */
  data: ScopeAncestorsResponseData;
  message: string;
  success: boolean;
}

/** Scope ancestors response data (used for OpenAPI documentation) */
export interface ScopeAncestorsResponseData {
  /** Ancestors ordered from immediate parent to root */
  ancestors: ScopeAncestorResponse[];
  instanceId: string;
  scopeId: string;
}

/** Global search response for `GET /api/runtime/search?q=`. */
export interface SearchResponse {
  connections?: ConnectionSummary[];
  runs: RunSummary[];
  spaces: Space[];
  workflows: WorkflowSummary[];
}

export interface SetAiToolRequest {
  tool: string;
}

export interface SetRoleRequest {
  role: string;
}

/** Request body for `PUT /api/live/clients/{clientId}/topics`. */
export interface SetTopicsRequest {
  topics?: string[];
}

export interface SetupCompany {
  description: string;
  name: string;
}

export interface SetupCompanyPatch {
  description?: string | null;
  name?: string | null;
}

export interface SetupPatch {
  aiTool?: string | null;
  areas?: HelpArea[] | null;
  company?: null | SetupCompanyPatch;
  gettingStartedDismissed?: boolean | null;
  /** @format int32 */
  page?: number | null;
  somethingElse?: string | null;
  structure?: null | Structure;
}

export interface SetupState {
  areas: HelpArea[];
  company: SetupCompany;
  finished: boolean;
  /** @format int32 */
  page: number;
  skipped?: boolean;
  skippedAt?: string | null;
  somethingElse: string;
  structure?: null | Structure;
}

export interface SkippedInvite {
  email: string;
  reason: SkippedReason;
}

/** What a writer last read: a version and its source checksum. */
export interface SourceBase {
  /** Its `checksum` as read. */
  checksum: string;
  /**
   * The version the writer read.
   * @format int32
   */
  version: number;
}

export interface Space {
  createdAt: string;
  dimensionId?: string | null;
  icon?: string | null;
  id: string;
  name: string;
  parentId?: string | null;
  path: SpaceRef[];
  slug: string;
}

export interface SpaceOverview {
  attention: AttentionItem[];
  children: SpaceRow[];
  connections: ConnectionSummary[];
  rollup: Rollup;
  scope: Scope;
  workflows: WorkflowSummary[];
}

export interface SpaceRef {
  id: string;
  name: string;
  slug: string;
}

/**
 * What removing a space moved, or would move with `dryRun`: each item placed
 * in it now lives in `movedTo`, and a tag of it became `tagMovedTo`, or was
 * dropped when that is absent.
 */
export interface SpaceRemoval {
  /** @format int64 */
  connections: number;
  dryRun: boolean;
  /** @format int64 */
  members: number;
  movedTo: string;
  spaceId: string;
  tagMovedTo?: string | null;
  /** @format int64 */
  triggers: number;
  /** @format int64 */
  workflows: number;
}

export interface SpaceRow {
  rollup: Rollup;
  space: Space;
  subSpaceNames: string[];
}

export interface SpacesResponse {
  dimensions: Dimension[];
  spaces: Space[];
}

export interface SshKeyscanKeyDto {
  /** OpenSSH key algorithm name (e.g. `ssh-ed25519`). */
  algorithm: string;
  /** OpenSSH SHA-256 fingerprint (`SHA256:...`) for out-of-band verification. */
  fingerprint: string;
  /** Validated `<algorithm> <base64>` string ready to paste into `host_keys`. */
  publicKey: string;
}

export interface SshKeyscanRequest {
  /** Bare hostname or IP address of the remote SSH/SFTP server. */
  host: string;
  /**
   * TCP port (defaults to 22).
   * @format int32
   * @min 0
   */
  port?: number | null;
}

export interface SshKeyscanResponse {
  host: string;
  keys: SshKeyscanKeyDto[];
  /**
   * @format int32
   * @min 0
   */
  port: number;
}

export interface Start {
  address?: string | null;
  id: string;
  label: string;
  type: StartType;
}

export interface StarterTemplateDto {
  /** Discovery category / tag (e.g., "ai-agent", "eval", "approvals"). */
  category: string;
  /** Human-readable description. */
  description: string;
  /** Stable identifier, e.g. "ai-agent", "document-extraction-eval", "approval-tool". */
  id: string;
  /** Complete runnable Runtara Lisp source. */
  lispSource: string;
  /** Display name. */
  name: string;
}

export interface StarterTemplatesResponse {
  templates: StarterTemplateDto[];
}

/** A filter on a run's published state (what its SetState steps wrote). */
export interface StateFilterDto {
  /** A top-level state field. */
  field: string;
  /** `eq`, `ne`, `in`, `lt`, `lte`, `gt`, `gte` or `exists`. */
  op: string;
  /**
   * A JSON string, number or boolean; an array of them for `in`; `true` or
   * `false` for `exists` (default `true`). A date-time string compares in
   * UTC. There is no `now`: pass the time you mean.
   */
  value?: object;
}

export interface StateSortDto {
  descending?: boolean;
  field: string;
}

export interface StatusLabel {
  text: string;
  tone: Tone;
}

/** Individual step event in the response */
export interface StepEventResponse {
  /** Associated checkpoint ID if any */
  checkpointId?: string | null;
  /**
   * When the event was created
   * @format date-time
   */
  createdAt: string;
  /** Event type (e.g., "custom") */
  eventType: string;
  /**
   * Event ID from the database
   * @format int64
   */
  id: number;
  /** Event payload (parsed JSON) */
  payload?: any;
  /** Event subtype (e.g., "step_debug_start", "step_debug_end") */
  subtype?: string | null;
}

/** Response wrapper for step events with total count */
export interface StepEventsResponse {
  /** Step events response data with pagination info */
  data: StepEventsResponseData;
  message: string;
  success: boolean;
}

/** Step events response data with pagination info */
export interface StepEventsResponseData {
  /** @min 0 */
  count: number;
  events: StepEventResponse[];
  instanceId: string;
  /**
   * @format int32
   * @min 0
   */
  limit: number;
  /**
   * @format int32
   * @min 0
   */
  offset: number;
  /**
   * @format int32
   * @min 0
   */
  totalCount: number;
  workflowId: string;
}

/** Response wrapper for step summaries (used for OpenAPI documentation) */
export interface StepSummariesResponse {
  /** Step summaries response data with pagination info (used for OpenAPI documentation) */
  data: StepSummariesResponseData;
  message: string;
  success: boolean;
}

/** Step summaries response data with pagination info (used for OpenAPI documentation) */
export interface StepSummariesResponseData {
  /** @min 0 */
  count: number;
  instanceId: string;
  /**
   * @format int32
   * @min 0
   */
  limit: number;
  /**
   * @format int32
   * @min 0
   */
  offset: number;
  steps: StepSummaryResponse[];
  /**
   * @format int32
   * @min 0
   */
  totalCount: number;
  workflowId: string;
}

/** Individual step summary in the response */
export interface StepSummaryResponse {
  /** Full execution attempt history for this step */
  attempts?: RunStepAttempt[];
  /** Ordered list of direct child scope IDs executed inside a loop/split step */
  childScopeIds?: string[] | null;
  /**
   * When the step completed (null if still running or `not_run`)
   * @format date-time
   */
  completedAt?: string | null;
  /** Connection metadata for this step, if any */
  connection?: null | RunStepConnection;
  /** Persisted decision metadata (note, approver, timestamp) for `WaitForSignal` steps. */
  decision?: null | RunStepDecision;
  /**
   * Execution duration in milliseconds
   * @format int64
   */
  durationMs?: number | null;
  /** Effect identifier for Agent/Fail steps (e.g., "ai-tools/chat-turn") */
  effect?: string | null;
  /** Error details (if failed) */
  error?: any;
  /**
   * The version the step ran on, for a step of an earlier version of the
   * workflow that the run's current version does not have (the run was
   * moved onto another version since); `null` for a step of the run's
   * current version.
   * @format int32
   */
  fromVersion?: number | null;
  /** Step input data */
  inputs?: any;
  /**
   * 0-based iteration index for steps executed inside a loop/split scope
   * @format int32
   * @min 0
   */
  iterationIndex?: number | null;
  /** Loop iteration summary stats, if applicable */
  iterationStats?: any;
  /** UI-friendly step kind label */
  kindLabel?: string | null;
  /**
   * Real launch wall-clock (epoch ms) of a parallel branch's async work.
   * @format int64
   */
  launchedAtMs?: number | null;
  /** Whether the author explicitly named this step */
  named?: boolean;
  /**
   * 1-based step number in graph execution order
   * @format int32
   */
  number?: number | null;
  /** Step output data (if completed) */
  outputs?: any;
  /** Parent scope ID for nesting */
  parentScopeId?: string | null;
  /** Step's scope ID for hierarchy */
  scopeId?: string | null;
  /**
   * Real settle wall-clock (epoch ms) of a parallel branch's async work.
   * @format int64
   */
  settledAtMs?: number | null;
  /**
   * When the step started (null when `not_run`)
   * @format date-time
   */
  startedAt?: string | null;
  /**
   * Step execution status: "not_run", "running", "suspended", "completed", "failed"
   * (or legacy MCP "completed" / "suspended" when filtered)
   */
  status: string;
  /** Unique step identifier */
  stepId: string;
  /** Human-readable step name */
  stepName?: string | null;
  /** Step type (e.g., "Http", "Transform", "Agent") */
  stepType: string;
}

export interface SubmitBatchRequestDto {
  answers?: AnswerManyItemDto[];
  note?: string | null;
  operationId?: string | null;
}

export interface SubmitWorkflowActionRequest {
  note?: string | null;
  operationId: string;
  payload: any;
  requestId: string;
}

export interface SuggestedDimension {
  key: string;
  label: string;
  name: string;
  noneLabel: string;
  noun: string;
  values: string[];
}

export interface Suggestion {
  app?: string | null;
  area: HelpArea;
  id: string;
  name: string;
  source: StartSource;
  sourceLabel: string;
}

export interface SuggestionsResponse {
  aiTool?: null | AiTool;
  suggestions: Suggestion[];
}

/** Workspace-level Tier 1 / Tier 2 blob storage configuration (`tenant_blob_config`). */
export interface TenantBlobConfigDto {
  bucket?: string | null;
  connectionId?: string | null;
  prefix?: string | null;
  storageMode: string;
  ttlPolicy: string;
}

/** Error response for agent testing */
export interface TestAgentErrorResponse {
  error: string;
  message?: string | null;
  success: boolean;
}

/**
 * Request body for testing an agent
 * @example {"connectionId":"e9af2f09-0666-43b2-9173-b1ce6ac0c739","input":{}}
 */
export interface TestAgentRequest {
  /**
   * Optional connection ID for agents that require connections (e.g., HTTP, Shopify).
   * If provided, the connection will be looked up and passed to the agent.
   * The connection must belong to the authenticated tenant and be in ACTIVE status.
   */
  connectionId?: string | null;
  /**
   * Input data for the agent (structure depends on the specific agent).
   * Most agents expect an object with specific fields, or an empty object {}.
   * If omitted, defaults to an empty object {}.
   * Example for country-name-to-iso-code: {"input": {"country_name": "Poland"}}
   * Example for calculate: {"input": {"expression": "2 + 2", "variables": {}}}
   */
  input?: object;
  /**
   * Optional within-tenant permission set narrowing what this agent test
   * launch may reach.
   */
  permissions?: object | null;
}

/** Response from testing an agent */
export interface TestAgentResponse {
  /** Which backend actually executed this call ("components" or "executor"). */
  engine?: null | ActiveEngine;
  error?: string | null;
  /** @format double */
  executionTimeMs: number;
  /** @format double */
  maxMemoryMb?: number | null;
  output?: any;
  success: boolean;
}

/** Aggregated AI token and cost totals. */
export interface TokenUsageTotalsDto {
  /**
   * Input tokens served from provider prompt cache.
   * @format int64
   * @min 0
   */
  cacheReadTokens: number;
  /**
   * Input tokens written to provider prompt cache.
   * @format int64
   * @min 0
   */
  cacheWriteTokens: number;
  /**
   * Total completed AI step calls.
   * @format int64
   * @min 0
   */
  calls: number;
  /**
   * Total output/completion tokens.
   * @format int64
   * @min 0
   */
  completionTokens: number;
  /**
   * Estimated USD cost computed at read time (`None` when unpriced / custom model).
   * @format double
   */
  estimatedCostUsd?: number | null;
  /**
   * Total input/prompt tokens (including cached tokens).
   * @format int64
   * @min 0
   */
  promptTokens: number;
  /**
   * Distinct runs (`instance_id`) that made at least one AI call in the rollup.
   * @format int64
   * @min 0
   */
  runsCount: number;
  /**
   * Sum of `prompt_tokens + completion_tokens`.
   * @format int64
   * @min 0
   */
  totalTokens: number;
}

/** Response payload for `PUT /api/live/clients/{clientId}/topics`. */
export interface TopicsResponse {
  cursor: string;
  topics: string[];
}

/** Versioned public connection update; mutable fields other than `version` are optional. */
export interface UpdateConnectionRequest {
  /** Explicit safe parameter patch used by schema-driven connection editors. */
  connectionParameterPatch?: null | ConnectionParameterPatch;
  defaultFor?: string[] | null;
  rateLimitConfig?: null | RateLimitConfigDto;
  /**
   * The secrets this request enters, sealed under the offer made for it
   * (`POST /connections/{id}/offer`). A secret is never sent readable: its
   * field in the patch holds `{"$entered": true}` and its value is in here.
   */
  sealedSecrets?: object | null;
  /** Optional home space id for organizing connections in the console. */
  spaceId?: string | null;
  /** Optional space tag ids in secondary dimensions. */
  tags?: string[] | null;
  title?: string | null;
  validUntil?: string | null;
  /**
   * Optimistic concurrency token returned by `editProjection.version`.
   * Every public update is guarded, including title-only updates.
   */
  version: string;
}

/** Request payload for updating an invocation trigger */
export interface UpdateInvocationTriggerRequest {
  /**
   * Whether the trigger is currently active
   * @example true
   */
  active?: boolean | null;
  /**
   * External app name for `APPLICATION` triggers (e.g. `"Shopify"`, `"Stripe"`).
   * @example "Shopify"
   */
  app?: string | null;
  /** Trigger-specific configuration in JSON format */
  configuration?: object | null;
  name?: string | null;
  /**
   * Remote tenant identifier for external system triggers
   * @example "remote-tenant-789"
   */
  remote_tenant_id?: string | null;
  /**
   * Whether only a single instance of this trigger should run at a time
   * @example false
   */
  single_instance?: boolean | null;
  /** Optional Space ID to move this trigger to. */
  space_id?: string | null;
  /** Optional replacement set of secondary-dimension tag Space IDs. */
  tags?: string[] | null;
  /** Type of trigger */
  trigger_type?: null | TriggerType;
  /**
   * Reference to the workflow to be invoked
   * @example "workflow-456"
   */
  workflow_id?: string | null;
}

export interface UpdateSpaceRequest {
  /** One emoji; `null` or `""` clears it, absent leaves it. */
  icon?: string | null;
  /** A new name. The slug follows it. */
  name?: string | null;
  /**
   * A new parent: the top space, or a space of the moved space's own
   * dimension. The moved space itself and the spaces inside it are refused,
   * and the top space itself does not move.
   */
  parentId?: string | null;
}

/** Patch payload for per-user workspace preferences. */
export interface UpdateUserPreferencesRequest {
  compactDensity?: boolean | null;
  defaultSpaceId?: string | null;
  studioDefaultMode?: string | null;
  theme?: string | null;
  timezone?: string | null;
}

/**
 * Request to change where a workflow sits: its space, and its tags (spaces of the other
 * dimensions). An absent field is left as it is; `tags` replaces the whole set.
 */
export interface UpdateWorkflowPlacementRequest {
  spaceId?: string | null;
  tags?: string[] | null;
}

export interface UpdateWorkflowRequest {
  /**
   * With `lispSource`: the version and checksum the caller last read. The
   * write is refused with `409 source_conflict` (and the current source)
   * when the version it would replace or follow no longer matches.
   */
  base?: null | SourceBase;
  /**
   * Refused: a workflow version is Lisp source (`lispSource`). Kept only
   * so a client that still sends it is told so.
   */
  executionGraph?: any;
  /** Optional visual canvas layout sidecar decoupled from `lispSource`. */
  layoutSidecar?: any;
  /**
   * Native DSL 4.0 Lisp workflow source. When provided, `executionGraph` is ignored
   * and metadata/validation/compilation run directly on the Lisp AST.
   */
  lispSource?: string | null;
  /**
   * Linear memory a run may use, in MiB (optional, keeps existing if not provided).
   * @format int32
   * @min 0
   */
  memoryMb?: number | null;
  /** Deprecated: a memory preset (S 8, M 64, L 128, XL 256 MiB). Use `memoryMb`. */
  memoryTier?: null | MemoryTier;
}

export interface UpdateWorkflowSlugRequest {
  /** The new slug (lowercase kebab, ≤64 chars, per-tenant unique). */
  slug: string;
}

export interface UpdateWorkspaceRequest {
  description?: string | null;
  name?: string | null;
  timeZone?: string | null;
}

/**
 * A parked run of a workflow that is not on a given image: one an upgrade
 * may move. Listed without being checked.
 */
export interface UpgradableRun {
  /**
   * When it started.
   * @format date-time
   */
  createdAt: string;
  /** The image it is on. */
  imageId: string;
  /** Its name (`<workflow>:<version>…`). */
  imageName: string;
  /** The run. */
  instanceId: string;
  /** Whether it is explicitly paused. */
  paused: boolean;
  /** Its label. */
  runLabel?: string | null;
  /**
   * When it wakes by itself, if it does.
   * @format date-time
   */
  sleepUntil?: string | null;
  /**
   * What it is parked on, as stored (`sleeping`, `waiting_signal`,
   * `waiting_instances`, …); none for a paused run.
   */
  terminationReason?: string | null;
  /**
   * The version it is on, read from the image's name; 0 if it says none.
   * @format int32
   */
  version: number;
  /**
   * Whether it is about to wake (its wake was claimed, or it is due
   * within moments): a check of it now is refused. A run not so marked
   * may still be refused, for an answer that arrived since.
   */
  wakesSoon: boolean;
}

/** A page of [`UpgradableRun`]s, in run id order. */
export interface UpgradableRuns {
  /** Pass as `after` for the next page; none on the last. */
  nextAfter?: string | null;
  /** The runs. */
  runs: UpgradableRun[];
  /**
   * How many such runs there are in all: on the first page only (asked
   * without `after`).
   * @format int64
   */
  total?: number | null;
}

/** A page of a workflow's parked runs not on the version named. */
export type UpgradableRunsPage = UpgradableRuns & {
  /** Its image. */
  toImageId: string;
  /**
   * The version they would move onto.
   * @format int32
   */
  toVersion: number;
};

/** What a move did. */
export interface UpgradeApplied {
  /** The image it was on. */
  fromImageId: string;
  /** The run. */
  instanceId: string;
  /**
   * The row of `instance_rebinds` it wrote.
   * @format int64
   */
  rebindId: number;
  /** The image it is on now. */
  toImageId: string;
  /** Whether the run was woken to run a step now. */
  woken: boolean;
}

/** What a move of a run onto another version is asked. */
export interface UpgradeApplyRequest {
  /** The decisions the check was given. */
  decisions?: Partial<Record<string, UpgradeDecision>>;
  /**
   * The fingerprint the check answered: the run is moved only while it
   * is as the check found it.
   */
  fingerprint: string;
  /**
   * The version, as the check named it.
   * @format int32
   */
  version?: number | null;
}

/** What a check found. */
export interface UpgradeCheck {
  /** Where the run's own version parks on replay. */
  baseline?: null | Position;
  /**
   * The steps that need a decision (the first only: a check stops there;
   * check again with a decision to find the next).
   */
  decisions: NeededDecision[];
  /** The run as the check saw it: a move is made only while it is still so. */
  fingerprint: string;
  /** The image the run is on. */
  fromImageId: string;
  /** Its name (`<workflow>:<version>…`). */
  fromImageName: string;
  /** The run. */
  instanceId: string;
  /** Records the target leaves behind. */
  orphaned: OrphanedRecord[];
  /**
   * Whether the run is explicitly paused: a move keeps it paused, and no
   * step may run on wake.
   */
  paused: boolean;
  /** Why the verdict is what it is, in order. */
  reasons: string[];
  /** Where the target parks. */
  target?: null | Position;
  /** The image the run would move onto. */
  toImageId: string;
  /** Its name. */
  toImageName: string;
  /** What the check found. */
  verdict: Verdict;
}

/** What a check of a run's upgrade is asked. */
export interface UpgradeCheckRequest {
  /**
   * What to do with each step an earlier check named, by its record key:
   * `{"action": "run"}`, `{"action": "skip"}` or
   * `{"action": "map", "from": "<old key>"}`.
   */
  decisions?: Partial<Record<string, UpgradeDecision>>;
  /**
   * The version to move the run onto; the workflow's current version
   * where none is named.
   * @format int32
   */
  version?: number | null;
}

/** What to do with a step the check named. */
export type UpgradeDecision =
  | {
      action: "run";
    }
  | {
      action: "skip";
    }
  | {
      action: "map";
      /** The key of the record moved. */
      from: string;
    };

/** A bulk upgrade. */
export interface UpgradeJob {
  /**
   * Who asked for it: the user id of the caller (the same kind of id as
   * a run's `startedByUser`, which a console resolves to a name); none
   * where nobody asked.
   */
  askedBy?: string | null;
  /**
   * Runs checked.
   * @format int32
   */
  checked: number;
  /**
   * When it was asked for.
   * @format date-time
   */
  createdAt: string;
  /**
   * When it was done.
   * @format date-time
   */
  finishedAt?: string | null;
  /**
   * The job.
   * @format uuid
   */
  id: string;
  /**
   * Runs moved.
   * @format int32
   */
  moved: number;
  /** What a run does at a step that needs a decision; `None`: it stays. */
  onUpgrade?: null | OnUpgrade;
  /** Where it stands. */
  state: UpgradeJobState;
  /**
   * Runs that stay on their version.
   * @format int32
   */
  stayed: number;
  /** Its image. */
  toImageId: string;
  /**
   * The version they move onto.
   * @format int32
   */
  toVersion: number;
  /**
   * Runs moved and woken to run a step.
   * @format int32
   */
  woken: number;
  /** The workflow whose runs move. */
  workflowId: string;
}

/** What a job did with one run. */
export interface UpgradeJobRun {
  /** The run. */
  instanceId: string;
  /** Whether it was moved. */
  moved: boolean;
  /** Why it stays, or what to know of its move. */
  reasons: string[];
  /**
   * When the run started; none once the run is gone.
   * @format date-time
   */
  runCreatedAt?: string | null;
  /** Its label, if it has one. */
  runLabel?: string | null;
  /**
   * How the run was started (`manual`, `schedule`, `webhook`,
   * `child_run`, …), as the server's run list says it.
   */
  startedBy?: string | null;
  /**
   * The user who started the run (their user id, as `startedByUser` in
   * the run list), when one did.
   */
  startedByUser?: string | null;
  /** Its last check's verdict. */
  verdict: Verdict;
  /**
   * When the job worked on it.
   * @format date-time
   */
  workedAt: string;
}

/** A job with the runs it worked on. */
export type UpgradeJobView = UpgradeJob & {
  /** Pass as `after` for the next page; none on the last. */
  nextAfter?: string | null;
  /** A page of what it did with each run, the latest first. */
  runs: UpgradeJobRun[];
};

/** What a bulk upgrade is asked. */
export interface UpgradeRunsRequest {
  /**
   * The version to move the workflow's runs onto; its current version
   * where none is named.
   * @format int32
   */
  version?: number | null;
}

/** Per-user workspace preferences. */
export interface UserPreferences {
  compactDensity?: boolean | null;
  defaultSpaceId?: string | null;
  studioDefaultMode?: string | null;
  theme?: string | null;
  timezone?: string | null;
}

/** Structured validation error with step context for frontend highlighting */
export interface ValidationErrorDto {
  /** Error code (e.g., "E023") */
  code: string;
  /**
   * 1-based column where the error starts.
   * @min 0
   */
  col?: number | null;
  /**
   * 1-based column where the error ends (exclusive).
   * @min 0
   */
  endCol?: number | null;
  /**
   * 1-based line where the error ends.
   * @min 0
   */
  endLine?: number | null;
  /**
   * The error's line with two lines of context, numbered as `read_source`
   * numbers them, and a caret line under the span.
   */
  excerpt?: string | null;
  /** Field name with the error (if applicable) */
  fieldName?: string | null;
  /**
   * The Split, While or WaitForSignal steps whose bodies hold `step_id`,
   * outermost first; absent for the root graph. Step ids are unique per
   * graph only, so this tells same-named steps in different bodies apart.
   */
  graphPath?: string[] | null;
  /** How to fix it, when the checker knows. */
  hint?: string | null;
  /**
   * 1-based line in the workflow's source where the error starts (the
   * child's source when `workflow_id` is set).
   * @min 0
   */
  line?: number | null;
  /** Human-readable error message */
  message: string;
  /** Additional step IDs involved (for errors spanning multiple steps) */
  relatedStepIds?: string[] | null;
  /** Step ID where the error occurred (if applicable) */
  stepId?: string | null;
  /**
   * Workflow the error belongs to when validation covered the full
   * embed closure: absent for the saved/root workflow itself, set to the
   * child workflow's id when the error lives in an embedded (grand)child.
   */
  workflowId?: string | null;
}

/** Response containing schemas from a specific workflow version's execution graph */
export interface VersionSchemasResponse {
  /** Input schema definition from the execution graph */
  inputSchema: any;
  /** Output schema definition from the execution graph */
  outputSchema: any;
  /**
   * State schema definition from the execution graph: the typed state a
   * run exposes. `{}` when the version declares none.
   */
  stateSchema: any;
  /** Variables defined in the execution graph */
  variables: any;
}

/**
 * Conditional visibility rule for a schema field.
 *
 * When attached to a field, the field is only shown in forms if the
 * referenced sibling field matches the condition. Only single-level
 * comparisons are supported — no complex boolean logic.
 *
 * Example:
 * ```json
 * { "field": "approved", "equals": false }
 * ```
 */
export interface VisibleWhen {
  /** Show this field when the sibling equals this value. */
  equals?: any;
  /** The sibling field name to check. */
  field: string;
  /** Show this field when the sibling does NOT equal this value. */
  notEquals?: any;
}

/** Public acknowledgement deliberately omits the top-level accepted response payload. */
export interface WorkflowActionReceipt {
  /** @format date-time */
  acceptedAt: string;
  decision?: null | DecisionDto;
  receiptId: string;
  requestId: string;
}

/** Workflow dependency record */
export interface WorkflowDependency {
  childVersionRequested: string;
  /** @format int32 */
  childVersionResolved: number;
  childWorkflowId: string;
  /** @format int32 */
  parentVersion: number;
  stepId: string;
}

/** Workflow dependent record (parent that depends on this workflow) */
export interface WorkflowDependent {
  /** @format int32 */
  childVersionResolved: number;
  /** @format int32 */
  parentVersion: number;
  parentWorkflowId: string;
  stepId: string;
}

export interface WorkflowDto {
  created: string;
  /**
   * The active/current version that will be used when executing this workflow
   * Can be set explicitly via the set-current-version endpoint, otherwise defaults to latest_version
   * @format int32
   */
  currentVersionNumber: number;
  description: string;
  executionGraph: any;
  /** @format int64 */
  executionTime?: number | null;
  /** @format int64 */
  executionTimeout?: number | null;
  finished?: string | null;
  id: string;
  inputSchema: any;
  /**
   * The highest version number that exists for this workflow
   * @format int32
   */
  lastVersionNumber: number;
  /** Optional visual canvas layout sidecar decoupled from `lispSource`. */
  layoutSidecar?: any;
  /** Native DSL 4.0 Lisp workflow source when authored in Lisp. */
  lispSource?: string | null;
  /**
   * Linear memory a run of this version may use, in MiB.
   * @format int32
   * @min 0
   */
  memoryMb?: number;
  name: string;
  /** Visual notes/annotations for the workflow canvas */
  notes?: Note[];
  outputSchema: any;
  /**
   * Folder path for organization (e.g., "/Sales/Shopify/")
   * Defaults to "/" (root folder)
   */
  path?: string;
  publishedAgent?: null | PublishedWorkflowAgentDto;
  /**
   * Stable, per-tenant-unique capability id — the workflow-as-agent exports
   * `runtara:agent-<slug>/capabilities`. Auto-derived from the name at
   * create time, editable via the dedicated slug endpoint, never re-derived
   * on rename. `None` only for rows created before the slug backfill ran.
   */
  slug?: string | null;
  spaceId?: string | null;
  started?: string | null;
  /**
   * Typed state a run of this version exposes (`executionGraph.stateSchema`).
   * A declaration only; `{}` when the version declares none.
   */
  stateSchema?: any;
  tags?: string[];
  updated: string;
  /** Default variable values (can be overridden at execution time) */
  variables?: any;
}

/** Response data for `POST /api/runtime/triggers/{id}/workflow`. */
export interface WorkflowFromTriggerResponse {
  editorUrl: string;
  runId: string;
  workflow: WorkflowSummary;
}

export interface WorkflowInstanceDto {
  /**
   * Runtime finish timestamp used by completion-date filters. May also be
   * present for a suspended attempt; absent until the runtime records it.
   */
  completedAt?: string | null;
  created: string;
  /** Currently open human decision request ID, if waiting on a signal/decision. */
  decisionId?: string | null;
  /**
   * Wall-clock duration in milliseconds (`null` while the run is live).
   * @format int64
   */
  durationMs?: number | null;
  /**
   * Instance-level failure reason. Carries the host-side crash reason (e.g. a
   * guest trap such as "guest memory limit exceeded") for runs that died without
   * the SDK reporting a terminal status, so the failure is not silent in the API.
   */
  error?: string | null;
  /** Latest failed step's structured error, batched into list results. */
  errorSummary?: null | OperationErrorSummary;
  /** @format double */
  executionDurationSeconds?: number | null;
  /**
   * Where a live execution stands: `running`, `waiting_in_process` (its
   * resources stay allocated while it waits), `suspended` (resources
   * released, wakes on its own) or `paused` (only a resume relaunches it).
   * Absent (`null`) for an execution that is not live.
   */
  executionPhase?: null | ExecutionPhase;
  /**
   * 1-based number of the step that failed when `status == "failed"`.
   * @format int32
   */
  failedStep?: number | null;
  /**
   * What the run's guest wrote to stdout and stderr, as its runner captured
   * it (the first capture is kept). Only on a single execution's detail;
   * absent when the runner keeps no capture, as for a durable embedded run.
   */
  guestOutput?: string | null;
  /** Whether this execution has pending human input requests (a step waiting for a signal) */
  hasPendingInput?: boolean;
  id: string;
  inputs: InstanceInputs;
  /** @format double */
  maxMemoryMb?: number | null;
  outputs?: any;
  /**
   * The execution whose `control:start` step started this one; absent for
   * executions started any other way.
   */
  parentInstanceId?: string | null;
  /**
   * Effective within-tenant permission set narrowing what this run (and any
   * children it starts) may reach. Absent when the run holds unrestricted
   * tenant authority.
   */
  permissions?: object | null;
  /** @format double */
  processingOverheadSeconds?: number | null;
  /** @format double */
  queueDurationSeconds?: number | null;
  /** UTC timestamp of the most recent manual retry-from-step, if any. */
  retriedAt?: string | null;
  /**
   * 1-based step number requested on the most recent manual retry-from-step, if any.
   * @format int32
   */
  retriedFromStep?: number | null;
  /** Optional immutable label supplied when the execution starts. */
  runLabel?: string | null;
  /** Space ID containing the workflow, if assigned. */
  spaceId?: string | null;
  /** Space path below top-level dimension (`""` when directly inside the top space). */
  spacePath?: string | null;
  /** UTC timestamp when execution actually started running (falls back to creation time when queued). */
  startedAt?: string | null;
  /** Trigger / initiator kind (`manual`, `schedule`, `webhook`, `child_run`, `sample`, `unknown`). */
  startedBy?: string | null;
  /** UTC timestamp when the run was initiated. */
  startedByAt?: string | null;
  /** The person who asked for the run (their subject), when one did. */
  startedByUser?: string | null;
  /**
   * The run's published state, as its SetState steps wrote it (declared by
   * the workflow's `stateSchema`). Query lists return only explicitly selected fields.
   */
  state?: any;
  /** When the published state last changed (RFC 3339). */
  stateUpdatedAt?: string | null;
  /** Current execution status */
  status: RunStatus;
  /** Human-readable status subtitle (failure error, wait reason, pause note, etc.). */
  statusText?: string | null;
  steps?: WorkflowStepDto[];
  /**
   * Why a `suspended` execution is not running; absent otherwise. Only a
   * `paused` run needs a resume: the others wake on their own (a signal,
   * the runs they wait on, a timer, or recovery).
   */
  suspensionReason?: null | SuspensionReason;
  tags?: string[];
  /** Reason for termination (set for all terminal states including successful completion) */
  terminationType?: null | TerminationType;
  updated: string;
  /**
   * Each time the run was moved onto another version of its workflow
   * while it was parked (an upgrade), oldest first. Absent for a run
   * never moved: it runs the version it started on.
   */
  upgrades?: RunUpgradeRecord[];
  /** @format int32 */
  usedVersion: number;
  /**
   * Workflow version number (alias for `usedVersion` on `RunDetail`).
   * @format int32
   */
  version?: number | null;
  /**
   * What the execution waits for, while it waits for its run label: the
   * label, the run holding it, and how many runs wait ahead of it.
   */
  waitingFor?: object | null;
  workflowId: string;
  /** Workflow name (populated when listing all executions) */
  workflowName?: string | null;
}

export interface WorkflowOverviewData {
  attention: AttentionItem[];
  connections: ConnectionSummary[];
  handsWorkTo?: null | WorkflowSummary;
  startedFrom: WorkflowSummary[];
  steps: WorkflowStepSummary[];
  /** @format int32 */
  version: number;
  workflow: WorkflowSummary;
}

/** The published workflow version a workflow-agent capability runs. */
export interface WorkflowRunTarget {
  /** The version has a path that parks (a durable wait or sleep). */
  parks?: boolean;
  /**
   * @format int32
   * @min 0
   */
  version: number;
  workflowId: string;
}

export interface WorkflowRuntimeAction {
  actionId: string;
  actionKey?: string | null;
  actionKind: string;
  context?: any;
  correlation?: any;
  id: string;
  inputSchema?: any;
  instanceId: string;
  label: string;
  message: string;
  requestId: string;
  /** @format date-time */
  requestedAt?: string | null;
  runtime: any;
  schemaFormat: string;
  signalId: string;
  status: string;
  targetId: string;
  targetKind: string;
  workflowId: string;
}

export interface WorkflowRuntimeActionPage {
  actions: WorkflowRuntimeAction[];
  page: WorkflowRuntimeActionPageInfo;
  workflowId: string;
}

export interface WorkflowRuntimeActionPageInfo {
  hasNextPage: boolean;
  /** @format int64 */
  offset: number;
  /** @format int64 */
  size: number;
  /** @format int64 */
  totalCount: number;
}

/** A workflow whose runs can be queried, with the state its runs keep. */
export interface WorkflowState {
  description?: string | null;
  name?: string | null;
  /**
   * Number of active records (non-removed labels) for this workflow, when runtime is available.
   * @format int64
   * @min 0
   */
  recordCount?: number | null;
  slug?: string | null;
  /**
   * The newest version's state schema: each field's type, label and
   * description, with nested `properties` and array `items`.
   */
  stateSchema: object;
  /**
   * Most recent record state update (or creation) timestamp, when runtime is available.
   * @format date-time
   */
  updatedAt?: string | null;
  workflowId: string;
}

export interface WorkflowStepDto {
  connectionDataId?: string | null;
  created: string;
  /** @format int64 */
  executionTime?: number | null;
  /** @format int64 */
  executionTimeout?: number | null;
  finished?: string | null;
  id: string;
  inputMapping?: any;
  inputs?: any;
  /** @format int32 */
  maxDepth?: number | null;
  nextStepId?: string | null;
  outputs?: any;
  started?: string | null;
  stepLabel?: string | null;
  stepName?: string | null;
  stepType?: string | null;
  subInstances?: string[];
  updated: string;
  workflowInstanceId?: string | null;
}

export interface WorkflowStepSummary {
  kindLabel: string;
  name: string;
  /** @min 0 */
  number: number;
}

export interface WorkflowSummary {
  id: string;
  lastRun?: null | LastRunSummary;
  latestFailedRunId?: string | null;
  name: string;
  needsAttention: boolean;
  needsConnection?: string | null;
  owner?: null | OwnerRef;
  publishedAgent?: null | PublishedWorkflowAgentDto;
  /** @format int64 */
  runsToday: number;
  /** @format int64 */
  samplesReceived: number;
  shares: string[];
  slug?: string | null;
  spaceId: string;
  spacePath: string;
  start?: null | Start;
  status: StatusLabel;
  /** @format int64 */
  stepCount: number;
  tags: string[];
  updated: string;
}

/** Per-workflow token, cost, and model breakdown. */
export type WorkflowUsageBreakdownDto = TokenUsageTotalsDto & {
  byModel: ModelUsageBreakdownDto[];
  workflowId: string;
  workflowName: string;
};

/** Response returned when workflow validation fails */
export interface WorkflowValidationErrorResponse {
  /** Summary message describing the validation failure */
  message: string;
  /** Always false for error responses */
  success: boolean;
  /** Detailed validation errors with step context */
  validationErrors: ValidationErrorDto[];
}

export interface WorkflowVersionInfoDto {
  /**
   * Raw compilation status from `workflow_compilations.compilation_status`.
   * `"success"`, `"failed"`, or `"pending"`. Null when the worker has
   * never written a row for this version (brand-new save). Lets the UI
   * distinguish "build failed, retry available" from "compile worker
   * hasn't picked it up yet".
   */
  compilationStatus?: string | null;
  /** Whether this version has been compiled */
  compiled: boolean;
  /** Timestamp when this version was compiled (RFC3339 format, null if not compiled) */
  compiledAt?: string | null;
  createdAt: string;
  /**
   * Error message recorded by the worker when compilation failed. Only
   * populated when `compilationStatus == "failed"`.
   */
  errorMessage?: string | null;
  /** Whether this is the current/active version used for execution */
  isActive: boolean;
  /**
   * Linear memory the compiled workflow allocates when it starts, in
   * bytes: its memory tier must be at least this. Null if the version
   * isn't compiled or was compiled before the floor was recorded.
   * @format int64
   */
  memoryFloorBytes?: number | null;
  /**
   * Size of the generated workflow-logic crate source files in bytes
   * (Cargo.toml + src/lib.rs + wit/world.wit + workflow.wac). Useful for
   * gauging how large the codegen output is for a workflow. Null when
   * the version pre-dates the column being added.
   * @format int32
   */
  packageSize?: number | null;
  updatedAt: string;
  versionId: string;
  /** @format int32 */
  versionNumber: number;
  /**
   * Size of the composed `workflow.wasm` binary in bytes. Populated on
   * successful compile; null if the version isn't compiled.
   * @format int32
   */
  wasmSize?: number | null;
  workflowId: string;
}

export interface Workspace {
  description: string;
  host: string;
  me: WorkspaceMe;
  name: string;
  tenantId: string;
  timeZone: string;
  topSpaceId: string;
}

/** Configured operational limits for a workspace (`None` means unlimited). */
export interface WorkspaceLimitsDto {
  /**
   * @format int32
   * @min 0
   */
  apiRequestsPerMinute?: number | null;
  /**
   * @format int32
   * @min 0
   */
  compilationsPerHour?: number | null;
  /**
   * @format int32
   * @min 0
   */
  maxApiKeys?: number | null;
  /**
   * @format int32
   * @min 0
   */
  maxConcurrentExecutions?: number | null;
  /**
   * @format int32
   * @min 0
   */
  maxWorkflows?: number | null;
  /**
   * @format int32
   * @min 0
   */
  workflowCallsPerMinute?: number | null;
}

/** Read-only workspace operational limits and current usage. */
export interface WorkspaceLimitsResponse {
  /** Configured operational limits for a workspace (`None` means unlimited). */
  limits: WorkspaceLimitsDto;
  managedBy: string;
  /** Live resource usage counts for a workspace. */
  usage: WorkspaceUsageDto;
}

export interface WorkspaceMe {
  id: string;
  initials: string;
  name: string;
  teamIds: string[];
}

/** Live resource usage counts for a workspace. */
export interface WorkspaceUsageDto {
  /**
   * @format int64
   * @min 0
   */
  activeExecutions: number;
  /**
   * @format int64
   * @min 0
   */
  apiKeys: number;
  /**
   * @format int64
   * @min 0
   */
  workflows: number;
}

export type QueryParamsType = Record<string | number, any>;
export type ResponseFormat = keyof Omit<Body, "body" | "bodyUsed">;

export interface FullRequestParams extends Omit<RequestInit, "body"> {
  /** set parameter to `true` for call `securityWorker` for this request */
  secure?: boolean;
  /** request path */
  path: string;
  /** content type of request body */
  type?: ContentType;
  /** query params */
  query?: QueryParamsType;
  /** format of response (i.e. response.json() -> format: "json") */
  format?: ResponseFormat;
  /** request body */
  body?: unknown;
  /** base url */
  baseUrl?: string;
  /** request cancellation token */
  cancelToken?: CancelToken;
}

export type RequestParams = Omit<
  FullRequestParams,
  "body" | "method" | "query" | "path"
>;

export interface ApiConfig<SecurityDataType = unknown> {
  baseUrl?: string;
  baseApiParams?: Omit<RequestParams, "baseUrl" | "cancelToken" | "signal">;
  securityWorker?: (
    securityData: SecurityDataType | null,
  ) => Promise<RequestParams | void> | RequestParams | void;
  customFetch?: typeof fetch;
}

export interface HttpResponse<D extends unknown, E extends unknown = unknown>
  extends Response {
  data: D;
  error: E;
}

type CancelToken = Symbol | string | number;

export type ContentType =
  | "application/json"
  | "application/vnd.api+json"
  | "multipart/form-data"
  | "application/x-www-form-urlencoded"
  | "text/plain";

export class HttpClient<SecurityDataType = unknown> {
  public baseUrl: string = "";
  private securityData: SecurityDataType | null = null;
  private securityWorker?: ApiConfig<SecurityDataType>["securityWorker"];
  private abortControllers = new Map<CancelToken, AbortController>();
  private customFetch = (...fetchParams: Parameters<typeof fetch>) =>
    fetch(...fetchParams);

  private baseApiParams: RequestParams = {
    credentials: "same-origin",
    headers: {},
    redirect: "follow",
    referrerPolicy: "no-referrer",
  };

  constructor(apiConfig: ApiConfig<SecurityDataType> = {}) {
    Object.assign(this, apiConfig);
  }

  public setSecurityData = (data: SecurityDataType | null) => {
    this.securityData = data;
  };

  protected encodeQueryParam(key: string, value: any) {
    const encodedKey = encodeURIComponent(key);
    return `${encodedKey}=${encodeURIComponent(typeof value === "number" ? value : `${value}`)}`;
  }

  protected addQueryParam(query: QueryParamsType, key: string) {
    return this.encodeQueryParam(key, query[key]);
  }

  protected addArrayQueryParam(query: QueryParamsType, key: string) {
    const value = query[key];
    return value.map((v: any) => this.encodeQueryParam(key, v)).join("&");
  }

  protected toQueryString(rawQuery?: QueryParamsType): string {
    const query = rawQuery || {};
    const keys = Object.keys(query).filter(
      (key) => "undefined" !== typeof query[key],
    );
    return keys
      .map((key) =>
        Array.isArray(query[key])
          ? this.addArrayQueryParam(query, key)
          : this.addQueryParam(query, key),
      )
      .join("&");
  }

  protected addQueryParams(rawQuery?: QueryParamsType): string {
    const queryString = this.toQueryString(rawQuery);
    return queryString ? `?${queryString}` : "";
  }

  private contentFormatters: Record<ContentType, (input: any) => any> = {
    ["application/json"]: (input: any) =>
      input !== null && (typeof input === "object" || typeof input === "string")
        ? JSON.stringify(input)
        : input,
    ["application/vnd.api+json"]: (input: any) =>
      input !== null && (typeof input === "object" || typeof input === "string")
        ? JSON.stringify(input)
        : input,
    ["text/plain"]: (input: any) =>
      input !== null && typeof input !== "string"
        ? JSON.stringify(input)
        : input,
    ["multipart/form-data"]: (input: any) => {
      if (input instanceof FormData) {
        return input;
      }

      return Object.keys(input || {}).reduce((formData, key) => {
        const property = input[key];
        formData.append(
          key,
          property instanceof Blob
            ? property
            : typeof property === "object" && property !== null
              ? JSON.stringify(property)
              : `${property}`,
        );
        return formData;
      }, new FormData());
    },
    ["application/x-www-form-urlencoded"]: (input: any) =>
      this.toQueryString(input),
  };

  protected mergeRequestParams(
    params1: RequestParams,
    params2?: RequestParams,
  ): RequestParams {
    return {
      ...this.baseApiParams,
      ...params1,
      ...(params2 || {}),
      headers: {
        ...(this.baseApiParams.headers || {}),
        ...(params1.headers || {}),
        ...((params2 && params2.headers) || {}),
      },
    };
  }

  protected createAbortSignal = (
    cancelToken: CancelToken,
  ): AbortSignal | undefined => {
    if (this.abortControllers.has(cancelToken)) {
      const abortController = this.abortControllers.get(cancelToken);
      if (abortController) {
        return abortController.signal;
      }
      return void 0;
    }

    const abortController = new AbortController();
    this.abortControllers.set(cancelToken, abortController);
    return abortController.signal;
  };

  public abortRequest = (cancelToken: CancelToken) => {
    const abortController = this.abortControllers.get(cancelToken);

    if (abortController) {
      abortController.abort();
      this.abortControllers.delete(cancelToken);
    }
  };

  public request = async <T = any, E = any>({
    body,
    secure,
    path,
    type,
    query,
    format,
    baseUrl,
    cancelToken,
    ...params
  }: FullRequestParams): Promise<HttpResponse<T, E>> => {
    const secureParams =
      ((typeof secure === "boolean" ? secure : this.baseApiParams.secure) &&
        this.securityWorker &&
        (await this.securityWorker(this.securityData))) ||
      {};
    const requestParams = this.mergeRequestParams(params, secureParams);
    const queryString = query && this.toQueryString(query);
    const payloadFormatter = this.contentFormatters[type || "application/json"];
    const responseFormat = format || requestParams.format;

    return this.customFetch(
      `${baseUrl || this.baseUrl || ""}${path}${queryString ? `?${queryString}` : ""}`,
      {
        ...requestParams,
        headers: {
          ...(requestParams.headers || {}),
          ...(type && type !== "multipart/form-data"
            ? { "Content-Type": type }
            : {}),
        },
        signal:
          (cancelToken
            ? this.createAbortSignal(cancelToken)
            : requestParams.signal) || null,
        body:
          typeof body === "undefined" || body === null
            ? null
            : payloadFormatter(body),
      },
    ).then(async (response) => {
      const r = response as HttpResponse<T, E>;
      r.data = null as unknown as T;
      r.error = null as unknown as E;

      const responseToParse = responseFormat ? response.clone() : response;
      const data = !responseFormat
        ? r
        : await responseToParse[responseFormat]()
            .then((data) => {
              if (r.ok) {
                r.data = data;
              } else {
                r.error = data;
              }
              return r;
            })
            .catch((e) => {
              r.error = e;
              return r;
            });

      if (cancelToken) {
        this.abortControllers.delete(cancelToken);
      }

      if (!response.ok) throw data;
      return data;
    });
  };
}

/**
 * @title Runtara API
 * @version 1
 * @license AGPL-3.0-or-later
 *
 * API for managing workflow definitions with versioning support
 */
export class Api<
  SecurityDataType extends unknown,
> extends HttpClient<SecurityDataType> {
  api = {
    /**
     * No description
     *
     * @tags live-controller
     * @name PutClientTopics
     * @summary Replace the active topic subscription set for an open SSE client (`PUT /api/live/clients/{clientId}/topics`).
     * @request PUT:/api/live/clients/{clientId}/topics
     * @secure
     */
    putClientTopics: (
      clientId: string,
      data: SetTopicsRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseTopicsResponse, ErrorResponse>({
        path: `/api/live/clients/${clientId}/topics`,
        method: "PUT",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags live-controller
     * @name GetLiveStream
     * @summary Open an SSE live event stream (`GET /api/live/stream`).
     * @request GET:/api/live/stream
     * @secure
     */
    getLiveStream: (
      query?: {
        /** Required client tab/connection identifier. */
        clientId?: string;
        /** Optional fallback cursor when `Last-Event-ID` header is absent. */
        lastEventId?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<void, ErrorResponse>({
        path: `/api/live/stream`,
        method: "GET",
        query: query,
        secure: true,
        ...params,
      }),

    /**
     * @description This is a PUBLIC endpoint (no JWT required) — called by the OAuth provider redirecting the user's browser after consent. The tenant comes from the flow the state names. A tenant this process does not serve is sent on to its own callback URL, which the edge routes to the process that serves it.
     *
     * @tags oauth-callback
     * @name TenantlessCallbackHandler
     * @summary Handle the OAuth2 provider callback, for a connection whose redirect URI names no tenant.
     * @request GET:/api/oauth/callback
     */
    tenantlessCallbackHandler: (
      query?: {
        /** Authorization code returned by the provider */
        code?: string;
        /** Opaque state value naming the flow */
        state?: string;
        /** Error code if the provider reports a failure */
        error?: string;
        /** Human-readable error description from the provider */
        error_description?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/oauth/callback`,
        method: "GET",
        query: query,
        ...params,
      }),

    /**
     * @description This is a PUBLIC endpoint (no JWT required) — called by the OAuth provider redirecting the user's browser after consent. The consent popup is then sent on to the console's landing page, which tells the console from the console's own origin.
     *
     * @tags oauth-callback
     * @name CallbackHandler
     * @summary Handle the OAuth2 provider callback, for a connection registered with its tenant's own redirect URI.
     * @request GET:/api/oauth/{tenant_id}/callback
     */
    callbackHandler: (
      tenantId: string,
      query?: {
        /** Authorization code returned by the provider */
        code?: string;
        /** Opaque state value naming the flow */
        state?: string;
        /** Error code if the provider reports a failure */
        error?: string;
        /** Human-readable error description from the provider */
        error_description?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/oauth/${tenantId}/callback`,
        method: "GET",
        query: query,
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name GetAiTool
     * @request GET:/api/onboarding/ai-tool
     * @secure
     */
    getAiTool: (params: RequestParams = {}) =>
      this.request<ApiResponseAiToolState, ErrorResponse>({
        path: `/api/onboarding/ai-tool`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name PutAiTool
     * @request PUT:/api/onboarding/ai-tool
     * @secure
     */
    putAiTool: (data: SetAiToolRequest, params: RequestParams = {}) =>
      this.request<ApiResponseAiToolState, ErrorResponse>({
        path: `/api/onboarding/ai-tool`,
        method: "PUT",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name GetGettingStarted
     * @request GET:/api/onboarding/getting-started
     * @secure
     */
    getGettingStarted: (params: RequestParams = {}) =>
      this.request<ApiResponseGettingStarted, ErrorResponse>({
        path: `/api/onboarding/getting-started`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name DismissGettingStarted
     * @request POST:/api/onboarding/getting-started/dismiss
     * @secure
     */
    dismissGettingStarted: (params: RequestParams = {}) =>
      this.request<ApiResponseGettingStarted, ErrorResponse>({
        path: `/api/onboarding/getting-started/dismiss`,
        method: "POST",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name CreateOrganisation
     * @request POST:/api/onboarding/organisation
     * @secure
     */
    createOrganisation: (
      data: CreateOrganisationRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseCreateOrganisationResponse, ErrorResponse>({
        path: `/api/onboarding/organisation`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name GetSetup
     * @request GET:/api/onboarding/setup
     * @secure
     */
    getSetup: (params: RequestParams = {}) =>
      this.request<ApiResponseSetupState, ErrorResponse>({
        path: `/api/onboarding/setup`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name PatchSetup
     * @request PATCH:/api/onboarding/setup
     * @secure
     */
    patchSetup: (data: SetupPatch, params: RequestParams = {}) =>
      this.request<ApiResponseSetupState, ErrorResponse>({
        path: `/api/onboarding/setup`,
        method: "PATCH",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name FinishSetup
     * @request POST:/api/onboarding/setup/finish
     * @secure
     */
    finishSetup: (params: RequestParams = {}) =>
      this.request<ApiResponseSetupState, ErrorResponse>({
        path: `/api/onboarding/setup/finish`,
        method: "POST",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name SkipSetup
     * @request POST:/api/onboarding/setup/skip
     * @secure
     */
    skipSetup: (params: RequestParams = {}) =>
      this.request<ApiResponseSetupState, ErrorResponse>({
        path: `/api/onboarding/setup/skip`,
        method: "POST",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name GetOrganisationSuggestion
     * @request GET:/api/onboarding/structures/{structure}/suggestion
     * @secure
     */
    getOrganisationSuggestion: (
      structure: string,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseOrganisationSuggestion, ErrorResponse>({
        path: `/api/onboarding/structures/${structure}/suggestion`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name GetSuggestions
     * @request GET:/api/onboarding/suggestions
     * @secure
     */
    getSuggestions: (params: RequestParams = {}) =>
      this.request<ApiResponseSuggestionsResponse, ErrorResponse>({
        path: `/api/onboarding/suggestions`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * @description Without `q`, `limit` and `cursor` the answer is the full list ([`ListAgentsResponse`]), as it always was. With any of them it is a page of the catalog's summaries ([`AgentsPage`]): the agents matching `q` (by their own or their capabilities' ids, names and descriptions), best match first, then by id; `nextCursor` continues it. A page carries an `ETag` and answers `304` to a matching `If-None-Match`.
     *
     * @tags agents-controller
     * @name ListAgentsHandler
     * @summary Get all available agents (without capabilities details).
     * @request GET:/api/runtime/agents
     */
    listAgentsHandler: (
      query?: {
        /**
         * Text to match against the agents' and their capabilities' ids,
         * names and descriptions (case- and diacritics-insensitive, at most 200
         * characters).
         */
        q?: string;
        /**
         * Page size: default 50, at most 200.
         * @min 0
         */
        limit?: number;
        /** The `nextCursor` of the previous page. */
        cursor?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ListAgentsAnswer, void>({
        path: `/api/runtime/agents`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags agents-controller
     * @name GetAgentHandler
     * @summary Get a specific agent by name
     * @request GET:/api/runtime/agents/{name}
     */
    getAgentHandler: (name: string, params: RequestParams = {}) =>
      this.request<any, void>({
        path: `/api/runtime/agents/${name}`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description With `q`, the capabilities matching it, best first, then by id; without, by id. A capability search group's `nextCursor` continues here with the same `q`.
     *
     * @tags agents-controller
     * @name ListAgentCapabilitiesHandler
     * @summary A page of one agent's capabilities, as summaries (no schemas).
     * @request GET:/api/runtime/agents/{name}/capabilities
     */
    listAgentCapabilitiesHandler: (
      name: string,
      query?: {
        /** Text to match (as for agents). Ordered best match first, then by id. */
        q?: string;
        /**
         * Page size: default 50, at most 200.
         * @min 0
         */
        limit?: number;
        /** The `nextCursor` of the previous page, or a search group's. */
        cursor?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<AgentCapabilitiesPage, void>({
        path: `/api/runtime/agents/${name}/capabilities`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags agents-controller
     * @name GetCapabilityHandler
     * @summary Get a specific capability within an agent
     * @request GET:/api/runtime/agents/{name}/capabilities/{capability_id}
     */
    getCapabilityHandler: (
      name: string,
      capabilityId: string,
      params: RequestParams = {},
    ) =>
      this.request<any, void>({
        path: `/api/runtime/agents/${name}/capabilities/${capabilityId}`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description Runs a single agent capability in isolation against the loaded WASM component or executor.
     *
     * @tags agents-controller
     * @name TestAgentHandler
     * @summary Test an agent capability with given input
     * @request POST:/api/runtime/agents/{name}/capabilities/{capability_id}/test
     */
    testAgentHandler: (
      name: string,
      capabilityId: string,
      data: TestAgentRequest,
      params: RequestParams = {},
    ) =>
      this.request<TestAgentResponse, TestAgentErrorResponse>({
        path: `/api/runtime/agents/${name}/capabilities/${capabilityId}/test`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags api-keys-controller
     * @name ListApiKeys
     * @summary List all API keys for the authenticated tenant. Key hashes are never exposed.
     * @request GET:/api/runtime/api-keys
     * @secure
     */
    listApiKeys: (params: RequestParams = {}) =>
      this.request<ApiKey[], void>({
        path: `/api/runtime/api-keys`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags api-keys-controller
     * @name CreateApiKey
     * @summary Create a new API key for the authenticated tenant. The plaintext key is returned ONCE in the response — store it securely.
     * @request POST:/api/runtime/api-keys
     * @secure
     */
    createApiKey: (data: CreateApiKeyRequest, params: RequestParams = {}) =>
      this.request<CreateApiKeyResponse, void>({
        path: `/api/runtime/api-keys`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Unlike [`revoke_api_key`] (a caller revoking their *own* key, gated by ownership), this deactivates another user's keys, so it is gated on the caller's role. It is the durable counterpart to the live membership gate: the membership gate denies a removed user's key while the `member:{sub}` entry is absent; this flips `is_revoked` and writes the Valkey denylist so the keys stay dead regardless of membership-policy mode, and show as revoked in listings. smo-management (which observes removals) is the intended caller on a member-remove event; an Owner/Admin can also invoke it directly to off-board someone immediately. Inferring removal inside runtara (auto-revoking on a `NOT_A_MEMBER` lookup) is deliberately avoided — a transient Valkey miss during a membership rewrite would permanently kill a valid key — so revocation is only ever driven by this explicit, authorized action.
     *
     * @tags api-keys-controller
     * @name RevokeUserKeys
     * @summary Revoke **every** API key issued by a given user in this tenant — the authoritative action for deactivating a departing member's keys (SYN-939, §6.2). Owner/Admin only.
     * @request POST:/api/runtime/api-keys/users/{user_id}/revoke
     * @secure
     */
    revokeUserKeys: (userId: string, params: RequestParams = {}) =>
      this.request<RevokeUserKeysResponse, void>({
        path: `/api/runtime/api-keys/users/${userId}/revoke`,
        method: "POST",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags api-keys-controller
     * @name RevokeApiKey
     * @summary Revoke an API key. The key can no longer be used for authentication.
     * @request DELETE:/api/runtime/api-keys/{id}
     * @secure
     */
    revokeApiKey: (id: string, params: RequestParams = {}) =>
      this.request<void, void>({
        path: `/api/runtime/api-keys/${id}`,
        method: "DELETE",
        secure: true,
        ...params,
      }),

    /**
     * No description
     *
     * @tags blobs-controller
     * @name InitBlobUploadHandler
     * @summary `POST /api/runtime/blobs/upload-init`
     * @request POST:/api/runtime/blobs/upload-init
     * @secure
     */
    initBlobUploadHandler: (
      data: BlobUploadInitRequest,
      params: RequestParams = {},
    ) =>
      this.request<BlobUploadInitResponse, ErrorResponse>({
        path: `/api/runtime/blobs/upload-init`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags blobs-controller
     * @name CommitBlobUploadHandler
     * @summary `POST /api/runtime/blobs/{blobId}/commit`
     * @request POST:/api/runtime/blobs/{blobId}/commit
     * @secure
     */
    commitBlobUploadHandler: (blobId: string, params: RequestParams = {}) =>
      this.request<BlobRef, ErrorResponse>({
        path: `/api/runtime/blobs/${blobId}/commit`,
        method: "POST",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * @description Mounted with `DefaultBodyLimit::disable()` so uploads larger than the 96 MiB buffered tenant limit stream directly over mTLS to the engine.
     *
     * @tags blobs-controller
     * @name UploadBlobContentHandler
     * @summary `PUT /api/runtime/blobs/{blobId}/content`
     * @request PUT:/api/runtime/blobs/{blobId}/content
     * @secure
     */
    uploadBlobContentHandler: (
      blobId: string,
      data: string,
      params: RequestParams = {},
    ) =>
      this.request<BlobUploadWritten, ErrorResponse>({
        path: `/api/runtime/blobs/${blobId}/content`,
        method: "PUT",
        body: data,
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags blobs-controller
     * @name GetBlobMetaHandler
     * @summary `GET /api/runtime/blobs/{blobId}/meta`
     * @request GET:/api/runtime/blobs/{blobId}/meta
     * @secure
     */
    getBlobMetaHandler: (blobId: string, params: RequestParams = {}) =>
      this.request<BlobRef, ErrorResponse>({
        path: `/api/runtime/blobs/${blobId}/meta`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags blobs-controller
     * @name GetBlobPreviewUrlHandler
     * @summary `GET /api/runtime/blobs/{blobId}/preview-url`
     * @request GET:/api/runtime/blobs/{blobId}/preview-url
     * @secure
     */
    getBlobPreviewUrlHandler: (blobId: string, params: RequestParams = {}) =>
      this.request<BlobPreviewUrlResponse, ErrorResponse>({
        path: `/api/runtime/blobs/${blobId}/preview-url`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * @description Answers each found capability under its agent (the agent as `GET /api/runtime/agents/{name}` answers it, with only the capabilities asked for), and lists apart those not found. Agents and capabilities are matched as the single lookups match them.
     *
     * @tags agents-controller
     * @name CapabilitySchemasHandler
     * @summary The full schemas of up to 100 capabilities at once.
     * @request POST:/api/runtime/capabilities/schemas
     */
    capabilitySchemasHandler: (
      data: CapabilitySchemasRequest,
      params: RequestParams = {},
    ) =>
      this.request<CapabilitySchemasResponse, void>({
        path: `/api/runtime/capabilities/schemas`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Each group is an agent's summary, its best `per_agent` matching capabilities, and a cursor for more of them (`GET /api/runtime/agents/{name}/capabilities?q=&cursor=`). Groups are ordered by their best match, then by agent id; `nextCursor` pages them. Ranking: an exact id or name, then a prefix, then a word prefix, then a substring of a name, then of a description; case- and diacritics-insensitive. An agent that matches by itself answers its capabilities as matches.
     *
     * @tags agents-controller
     * @name SearchCapabilitiesHandler
     * @summary Search capabilities across every agent, grouped by agent.
     * @request GET:/api/runtime/capabilities/search
     */
    searchCapabilitiesHandler: (
      query?: {
        /** Text to match (as for agents). */
        q?: string;
        /**
         * Groups (agents) per page: default 50, at most 200.
         * @min 0
         */
        limit?: number;
        /** The `nextCursor` of the previous page. */
        cursor?: string;
        /**
         * Capabilities per group: default 5, at most 50.
         * @min 0
         */
        per_agent?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<CapabilitySearchResponse, void>({
        path: `/api/runtime/capabilities/search`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name ListConnectionsHandler
     * @summary List all connections for a tenant SECURITY: Does NOT return connection_parameters field
     * @request GET:/api/runtime/connections
     */
    listConnectionsHandler: (
      query?: {
        /** Filter by integration ID (connection type identifier) */
        integrationId?: string;
        /** Filter by status (UNKNOWN, ACTIVE, REQUIRES_RECONNECTION, INVALID_CREDENTIALS, PENDING_CONFIRMATION) */
        status?: string;
        /** Include rate limit statistics for each connection */
        includeRateLimitStats?: boolean;
        /** Time interval for rate limit stats: 1h, 24h, 7d, 30d (default: 24h) */
        interval?: string;
        /** Optional view mode (`summary` returns a paginated `Page<ConnectionSummary>` envelope) */
        view?: string;
        /** Optional space filter for summary views */
        spaceId?: string;
        /** Optional tag cut filter for summary views */
        cut?: string;
        /** Include descendant spaces when `spaceId` is set */
        deep?: boolean;
        /** Optional substring search on connection title/type */
        q?: string;
        /** Optional flag filter (`attention`) */
        flag?: string;
        /** Optional sort (`health` | `name`) */
        sort?: string;
        /**
         * 0-based page index (for `view=summary`)
         * @format int32
         * @min 0
         */
        page?: number;
        /**
         * Page size (clamped 1..=200 for `view=summary`)
         * @format int32
         * @min 0
         */
        size?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<ListConnectionsResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name CreateConnectionHandler
     * @summary Create a new connection
     * @request POST:/api/runtime/connections
     */
    createConnectionHandler: (
      data: CreateConnectionRequest,
      params: RequestParams = {},
    ) =>
      this.request<CreateConnectionResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Returns the canonical list of authentication / credential types. Used by the frontend to populate auth type selectors when creating connections.
     *
     * @tags connections-controller
     * @name ListConnectionAuthTypesHandler
     * @summary List all connection auth types
     * @request GET:/api/runtime/connections/auth-types
     */
    listConnectionAuthTypesHandler: (params: RequestParams = {}) =>
      this.request<ListConnectionAuthTypesResponse, any>({
        path: `/api/runtime/connections/auth-types`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description Returns the canonical list of connection categories with display names and descriptions. Used by the frontend to populate category filters and grouping UI.
     *
     * @tags connections-controller
     * @name ListConnectionCategoriesHandler
     * @summary List all connection categories
     * @request GET:/api/runtime/connections/categories
     */
    listConnectionCategoriesHandler: (params: RequestParams = {}) =>
      this.request<ListConnectionCategoriesResponse, any>({
        path: `/api/runtime/connections/categories`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description Takes the request that will create the connection, with `{"$entered": true}` in place of each secret and no `sealedSecrets`. Answers with seal's offer and the id the connection will have. The secrets are sealed under the offer as one JSON object of field name to value, and the same request is then saved with that envelope as `sealedSecrets` and the id as `connectionId`.
     *
     * @tags connections-controller
     * @name OfferForCreateHandler
     * @summary What to seal a new connection's secrets under
     * @request POST:/api/runtime/connections/offer
     */
    offerForCreateHandler: (
      data: CreateConnectionRequest,
      params: RequestParams = {},
    ) =>
      this.request<ConnectionOfferResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/offer`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Automatically searches for connections that match the operator using: - Direct match: connection_type = operatorName (case-insensitive) - Integration match: integration_id IN operator.integrationIds For example, the "OpenAI" operator finds connections with: - connection_type = "openai" (direct OpenAI connections) - integration_id = "openai_api_key" (HTTP connections for OpenAI) The operator's supported integration_ids are automatically looked up from the operator registry. SECURITY: Does NOT return connection_parameters field
     *
     * @tags connections-controller
     * @name GetConnectionsByOperatorHandler
     * @summary Get connections by operator name
     * @request GET:/api/runtime/connections/operator/{operatorName}
     */
    getConnectionsByOperatorHandler: (
      operatorName: string,
      query?: {
        /** Filter by status (UNKNOWN, ACTIVE, REQUIRES_RECONNECTION, INVALID_CREDENTIALS, PENDING_CONFIRMATION) */
        status?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ListConnectionsResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/operator/${operatorName}`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * @description Connects just far enough to capture the server's offered host key before aborting without authenticating. Private/loopback/metadata addresses are blocked unless explicitly allowlisted by deployment configuration.
     *
     * @tags connections-controller
     * @name SshKeyscanHandler
     * @summary Fetch an SSH/SFTP server's public host key and SHA-256 fingerprint.
     * @request POST:/api/runtime/connections/ssh-keyscan
     */
    sshKeyscanHandler: (data: SshKeyscanRequest, params: RequestParams = {}) =>
      this.request<SshKeyscanResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/ssh-keyscan`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections
     * @name TestUnsavedConnectionHandler
     * @summary Test a connection before it is saved: the body is the request `POST /connections` would save, its secrets sealed under an offer (`POST /connections/offer`). Nothing is stored. Only a type whose request carries the connection's own credential can be tested before it is saved.
     * @request POST:/api/runtime/connections/test
     */
    testUnsavedConnectionHandler: (
      data: CreateConnectionRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseConnectionTestResult, void>({
        path: `/api/runtime/connections/test`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Returns all registered connection types with their parameter schemas. This endpoint is used by the frontend to dynamically generate connection forms.
     *
     * @tags connections-controller
     * @name ListConnectionTypesHandler
     * @summary List all available connection types
     * @request GET:/api/runtime/connections/types
     */
    listConnectionTypesHandler: (params: RequestParams = {}) =>
      this.request<ListConnectionTypesResponse, any>({
        path: `/api/runtime/connections/types`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description Returns the connection type schema for the given integration_id. This endpoint is used by the frontend to get the form schema for a specific connection type.
     *
     * @tags connections-controller
     * @name GetConnectionTypeHandler
     * @summary Get a specific connection type by integration_id
     * @request GET:/api/runtime/connections/types/{integration_id}
     */
    getConnectionTypeHandler: (
      integrationId: string,
      params: RequestParams = {},
    ) =>
      this.request<ConnectionTypeResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/types/${integrationId}`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name GetConnectionHandler
     * @summary Get a single connection by ID SECURITY: Does NOT return connection_parameters field
     * @request GET:/api/runtime/connections/{id}
     */
    getConnectionHandler: (
      id: string,
      query?: {
        include?: string | null;
      },
      params: RequestParams = {},
    ) =>
      this.request<ConnectionResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name UpdateConnectionHandler
     * @summary Update a connection
     * @request PUT:/api/runtime/connections/{id}
     */
    updateConnectionHandler: (
      id: string,
      data: UpdateConnectionRequest,
      params: RequestParams = {},
    ) =>
      this.request<ConnectionResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}`,
        method: "PUT",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name DeleteConnectionHandler
     * @summary Delete a connection
     * @request DELETE:/api/runtime/connections/{id}
     */
    deleteConnectionHandler: (id: string, params: RequestParams = {}) =>
      this.request<DeleteConnectionResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}`,
        method: "DELETE",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name GetConnectionMetadataHandler
     * @summary Resolve a connection to its non-secret runtime/editor descriptor.
     * @request GET:/api/runtime/connections/{id}/metadata
     */
    getConnectionMetadataHandler: (id: string, params: RequestParams = {}) =>
      this.request<ConnectionDescriptor, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/metadata`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description The frontend should open this URL in a popup window, in the same browser: the response sets a cookie, for this flow alone, that the callback needs. After user consent, the provider redirects to the connection's redirect URI.
     *
     * @tags connections-controller
     * @name AuthorizeHandler
     * @summary Generate an OAuth2 authorization URL for a connection.
     * @request GET:/api/runtime/connections/{id}/oauth/authorize
     */
    authorizeHandler: (id: string, params: RequestParams = {}) =>
      this.request<OAuthAuthorizeResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/oauth/authorize`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name ConfirmHandler
     * @summary Confirm the authorization a flow started without a browser obtained: the connection becomes usable. Only a member signed in to the console.
     * @request POST:/api/runtime/connections/{id}/oauth/confirm
     */
    confirmHandler: (
      id: string,
      data: OAuthPendingDecision,
      params: RequestParams = {},
    ) =>
      this.request<void, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/oauth/confirm`,
        method: "POST",
        body: data,
        type: "application/json",
        ...params,
      }),

    /**
     * @description Whoever opens the link authorizes at the provider; the connection then waits as `PENDING_CONFIRMATION`, unusable, until a member confirms it in the console within 15 minutes.
     *
     * @tags connections-controller
     * @name LinkHandler
     * @summary Start an OAuth2 flow without a browser, for an API client or an MCP tool to hand someone a link.
     * @request POST:/api/runtime/connections/{id}/oauth/link
     */
    linkHandler: (id: string, params: RequestParams = {}) =>
      this.request<OAuthLinkResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/oauth/link`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name PendingHandler
     * @summary What a connection's authorization waiting for confirmation connected, and who started it. No secrets.
     * @request GET:/api/runtime/connections/{id}/oauth/pending
     */
    pendingHandler: (id: string, params: RequestParams = {}) =>
      this.request<OAuthPendingResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/oauth/pending`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name RejectHandler
     * @summary Reject the authorization a flow started without a browser obtained: its tokens are dropped and revoked at the provider. Only a member signed in to the console.
     * @request POST:/api/runtime/connections/{id}/oauth/reject
     */
    rejectHandler: (
      id: string,
      data: OAuthPendingDecision,
      params: RequestParams = {},
    ) =>
      this.request<void, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/oauth/reject`,
        method: "POST",
        body: data,
        type: "application/json",
        ...params,
      }),

    /**
     * @description Takes the request that will update the connection, with `{"$entered": true}` in place of each secret and no `sealedSecrets`. The secrets are sealed under the offer as one JSON object of field name to value, and the same request is then saved with that envelope as `sealedSecrets`.
     *
     * @tags connections-controller
     * @name OfferForUpdateHandler
     * @summary What to seal the secrets an update enters under
     * @request POST:/api/runtime/connections/{id}/offer
     */
    offerForUpdateHandler: (
      id: string,
      data: UpdateConnectionRequest,
      params: RequestParams = {},
    ) =>
      this.request<ConnectionOfferResponse, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/offer`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name GetConnectionOverviewHandler
     * @summary Get connection overview (R4 compat: connection summary + usedBy workflows)
     * @request GET:/api/runtime/connections/{id}/overview
     */
    getConnectionOverviewHandler: (id: string, params: RequestParams = {}) =>
      this.request<any, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/overview`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections-controller
     * @name ResolveConnectionResourceHandler
     * @summary Enumerate a resource exposed by a tenant-owned connection.
     * @request POST:/api/runtime/connections/{id}/resources
     */
    resolveConnectionResourceHandler: (
      id: string,
      data: ConnectionResourceRequest,
      params: RequestParams = {},
    ) =>
      this.request<ConnectionResourcePage, ConnectionErrorResponse>({
        path: `/api/runtime/connections/${id}/resources`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags connections
     * @name TestConnectionHandler
     * @summary Test a saved connection: one cheap request through it, as a run makes one. Its status follows the answer: `ACTIVE` when the credentials were accepted, `INVALID_CREDENTIALS` when they were refused, unchanged when the provider could not be reached or answered otherwise.
     * @request POST:/api/runtime/connections/{id}/test
     */
    testConnectionHandler: (id: string, params: RequestParams = {}) =>
      this.request<ApiResponseConnectionTestResult, void>({
        path: `/api/runtime/connections/${id}/test`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name CreateDimension
     * @request POST:/api/runtime/dimensions
     * @secure
     */
    createDimension: (
      data: CreateDimensionRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseDimension, ErrorResponse>({
        path: `/api/runtime/dimensions`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name RunWorkflowSyncForCallerGet
     * @summary OpenAPI documentation stub for `GET /api/runtime/events/http-sync/{workflow_id}`.
     * @request GET:/api/runtime/events/http-sync/{workflow_id}
     */
    runWorkflowSyncForCallerGet: (
      workflowId: string,
      query?: {
        /** Exact immutable reference: 1–1024 printable ASCII bytes, not all spaces. */
        runLabel?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/events/http-sync/${workflowId}`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name RunWorkflowSyncForCallerPut
     * @summary OpenAPI documentation stub for `PUT /api/runtime/events/http-sync/{workflow_id}`.
     * @request PUT:/api/runtime/events/http-sync/{workflow_id}
     */
    runWorkflowSyncForCallerPut: (
      workflowId: string,
      data: string,
      query?: {
        /** Exact immutable reference: 1–1024 printable ASCII bytes, not all spaces. */
        runLabel?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/events/http-sync/${workflowId}`,
        method: "PUT",
        query: query,
        body: data,
        format: "json",
        ...params,
      }),

    /**
     * @description Requires authentication and `workflow:execute` authorization (enforced by the tenant router and independently on the engine wire). Accepts GET, POST, PUT, DELETE, and PATCH; non-sensitive request metadata (method, URI, headers, body) is forwarded to the workflow as inputs. Always executes the current version of the workflow in the authenticated caller's tenant.
     *
     * @tags workflow-controller
     * @name RunWorkflowSyncForCaller
     * @summary Execute a workflow synchronously and return its result in the HTTP response.
     * @request POST:/api/runtime/events/http-sync/{workflow_id}
     */
    runWorkflowSyncForCaller: (
      workflowId: string,
      data: string,
      query?: {
        /** Exact immutable reference: 1–1024 printable ASCII bytes, not all spaces. */
        runLabel?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/events/http-sync/${workflowId}`,
        method: "POST",
        query: query,
        body: data,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name RunWorkflowSyncForCallerDelete
     * @summary OpenAPI documentation stub for `DELETE /api/runtime/events/http-sync/{workflow_id}`.
     * @request DELETE:/api/runtime/events/http-sync/{workflow_id}
     */
    runWorkflowSyncForCallerDelete: (
      workflowId: string,
      query?: {
        /** Exact immutable reference: 1–1024 printable ASCII bytes, not all spaces. */
        runLabel?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/events/http-sync/${workflowId}`,
        method: "DELETE",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name RunWorkflowSyncForCallerPatch
     * @summary OpenAPI documentation stub for `PATCH /api/runtime/events/http-sync/{workflow_id}`.
     * @request PATCH:/api/runtime/events/http-sync/{workflow_id}
     */
    runWorkflowSyncForCallerPatch: (
      workflowId: string,
      data: string,
      query?: {
        /** Exact immutable reference: 1–1024 printable ASCII bytes, not all spaces. */
        runLabel?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/events/http-sync/${workflowId}`,
        method: "PATCH",
        query: query,
        body: data,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Event Capture
     * @name CaptureHttpEventGet
     * @summary OpenAPI documentation stub for `GET /api/runtime/events/http/{trigger_id}/{action}`.
     * @request GET:/api/runtime/events/http/{trigger_id}/{action}
     */
    captureHttpEventGet: (
      triggerId: string,
      action: string,
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/events/http/${triggerId}/${action}`,
        method: "GET",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Event Capture
     * @name CaptureHttpEventPut
     * @summary OpenAPI documentation stub for `PUT /api/runtime/events/http/{trigger_id}/{action}`.
     * @request PUT:/api/runtime/events/http/{trigger_id}/{action}
     */
    captureHttpEventPut: (
      triggerId: string,
      action: string,
      data: string,
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/events/http/${triggerId}/${action}`,
        method: "PUT",
        body: data,
        ...params,
      }),

    /**
     * @description When a trigger is found for the given trigger_id: 1. Looks up the trigger in invocation_trigger table 2. Validates trigger is active 3. Commits a TriggerEvent plus admission reservation to the durable outbox 4. Returns instance_id for tracking Returns 404 if trigger is not found. Accepts ANY HTTP method (GET, POST, PUT, DELETE, PATCH, etc.) Body is optional and can be any content type including multipart/form-data
     *
     * @tags Event Capture
     * @name CaptureHttpEvent
     * @summary HTTP trigger execution endpoint
     * @request POST:/api/runtime/events/http/{trigger_id}/{action}
     */
    captureHttpEvent: (
      triggerId: string,
      action: string,
      data: string,
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/events/http/${triggerId}/${action}`,
        method: "POST",
        body: data,
        ...params,
      }),

    /**
     * No description
     *
     * @tags Event Capture
     * @name CaptureHttpEventDelete
     * @summary OpenAPI documentation stub for `DELETE /api/runtime/events/http/{trigger_id}/{action}`.
     * @request DELETE:/api/runtime/events/http/{trigger_id}/{action}
     */
    captureHttpEventDelete: (
      triggerId: string,
      action: string,
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/events/http/${triggerId}/${action}`,
        method: "DELETE",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Event Capture
     * @name CaptureHttpEventPatch
     * @summary OpenAPI documentation stub for `PATCH /api/runtime/events/http/{trigger_id}/{action}`.
     * @request PATCH:/api/runtime/events/http/{trigger_id}/{action}
     */
    captureHttpEventPatch: (
      triggerId: string,
      action: string,
      data: string,
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/events/http/${triggerId}/${action}`,
        method: "PATCH",
        body: data,
        ...params,
      }),

    /**
     * No description
     *
     * @tags executions-controller
     * @name ListAllExecutionsHandler
     * @summary List all executions across all workflows with filtering, sorting, and pagination
     * @request GET:/api/runtime/executions
     */
    listAllExecutionsHandler: (
      query?: {
        /** View mode: omit for legacy `WorkflowInstanceDto` page, or `"summary"` for `RunSummary` page. */
        view?: string;
        /** Optional root/ancestor space scope (`SpaceService`). */
        spaceId?: string;
        /** Optional dimension branch cut within the space scope. */
        cut?: string;
        /**
         * Display status bucket filter when `view=summary`:
         * `all` (default), `failed`, `turned_away`, `suspended`, `running`, `completed`, `cancelled`.
         */
        show?: string;
        /** Time range preset (`today`, `yesterday`, `7d`, `custom`; defaults to `today` when `view=summary`). */
        range?: string;
        /** Case-insensitive literal substring search across execution labels and metadata. */
        search?: string;
        /** Exact execution label (duplicates are returned). */
        runLabel?: string;
        /**
         * Only the children of this run: the executions its `control:start`
         * steps started.
         */
        parentInstanceId?: string;
        /**
         * Only the runs this space's workflows handed to another space: runs
         * started by a run of one of its workflows whose own workflow is in a
         * different space from that parent's (a sub-space counts). Only runs that
         * launched; it is the space rollup's `handoffsToday` when given its
         * `handoffsSince` as `createdFrom`. Combine with `workflowId` for one of
         * its `handsWorkTo` rows.
         */
        handoffFromSpaceId?: string;
        /** A dimension branch cut within `handoffFromSpaceId`, as the rollup's. */
        handoffCut?: string;
        /**
         * Page number (0-based, default: 0)
         * @format int32
         */
        page?: number;
        /**
         * Page size (default: 20, max: 100)
         * @format int32
         */
        size?: number;
        /** Filter by workflow ID */
        workflowId?: string;
        /**
         * Filter by status. Comma-separated, lowercase; an execution matches if it
         * holds any one of them (queued, compiling, running, suspended, completed,
         * failed, timeout, cancelled).
         */
        status?: string;
        /**
         * Filter by created date - from (inclusive, ISO 8601)
         * @format date-time
         */
        createdFrom?: string;
        /**
         * Filter by created date - to (inclusive, ISO 8601)
         * @format date-time
         */
        createdTo?: string;
        /**
         * Filter by completed date - from (inclusive, ISO 8601)
         * @format date-time
         */
        completedFrom?: string;
        /**
         * Filter by completed date - to (inclusive, ISO 8601)
         * @format date-time
         */
        completedTo?: string;
        /** Sort by field (default: completedAt). Options: createdAt, completedAt, status, workflowId */
        sortBy?: string;
        /** Sort order (default: desc). Options: asc, desc */
        sortOrder?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ListAllExecutionsResponse, any>({
        path: `/api/runtime/executions`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags executions-controller
     * @name QueryExecutionsHandler
     * @summary List executions filtered by published state (plus the GET listing's filters), optionally projecting selected state fields.
     * @request POST:/api/runtime/executions/query
     */
    queryExecutionsHandler: (
      data: QueryExecutionsRequest,
      params: RequestParams = {},
    ) =>
      this.request<ListAllExecutionsResponse, any>({
        path: `/api/runtime/executions/query`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags executions-controller
     * @name ExecutionSummaryHandler
     * @request POST:/api/runtime/executions/summary
     */
    executionSummaryHandler: (
      data: ExecutionSummaryRequest,
      params: RequestParams = {},
    ) =>
      this.request<ExecutionSummaryResponse, any>({
        path: `/api/runtime/executions/summary`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name AcceptInvitation
     * @request POST:/api/runtime/invitations/accept
     * @secure
     */
    acceptInvitation: (
      data: AcceptInvitationRequest,
      params: RequestParams = {},
    ) =>
      this.request<AcceptedInvitation, PlainErrorResponse>({
        path: `/api/runtime/invitations/accept`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description The role is read from the tenant's members (attached to [`AuthContext`] by the auth middleware) — **never** from the token, which doesn't carry it. `permissions` lists only what the caller may do (its role's non-`Deny` grants), with the access level (`allow`/`own`) so the SPA can show/hide controls. In `local`/`trust_proxy` modes the caller acts as Owner, minus `user_management:access`: without an identity provider there are no people to manage. A scoped API key reports the *intersection* of its role's grants and its scope, so what `/me` advertises is what the credential can actually do rather than what its issuing user could. `scope` is echoed alongside so a client can tell a narrowed key from a demoted user. See `docs/users.md`.
     *
     * @tags workspace-controller
     * @name MeHandler
     * @summary The authenticated caller's identity + effective permissions for this tenant.
     * @request GET:/api/runtime/me
     */
    meHandler: (params: RequestParams = {}) =>
      this.request<MeResponse, any>({
        path: `/api/runtime/me`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name GetUserPreferences
     * @request GET:/api/runtime/me/preferences
     * @secure
     */
    getUserPreferences: (params: RequestParams = {}) =>
      this.request<ApiResponseUserPreferences, ErrorResponse>({
        path: `/api/runtime/me/preferences`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name UpdateUserPreferences
     * @request PATCH:/api/runtime/me/preferences
     * @secure
     */
    updateUserPreferences: (
      data: UpdateUserPreferencesRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseUserPreferences, ErrorResponse>({
        path: `/api/runtime/me/preferences`,
        method: "PATCH",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name MyTenantsHandler
     * @summary The tenants the caller may act in, with their name and role in each: their memberships, read by the engine. The console picks and switches tenants by this. Without an identity provider a caller has one tenant, the one it authenticated for.
     * @request GET:/api/runtime/me/tenants
     */
    myTenantsHandler: (params: RequestParams = {}) =>
      this.request<MyTenantsResponse, any>({
        path: `/api/runtime/me/tenants`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags metadata
     * @name GetLlmModelsHandler
     * @summary Get static LLM model metadata, for choosing the model a workflow calls.
     * @request GET:/api/runtime/metadata/llm-models
     * @secure
     */
    getLlmModelsHandler: (
      query?: {
        /**
         * Provider or connection integration ID: "bedrock" (default), "aws_credentials",
         * "bedrock_api_key", "openai", "openai_api_key", "gemini", "gemini_api_key",
         * "anthropic", "anthropic_api_key", "mistral", "mistral_api_key", "openai_compatible".
         */
        provider?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<LlmModelsCatalogResponse, LlmModelsErrorResponse>({
        path: `/api/runtime/metadata/llm-models`,
        method: "GET",
        query: query,
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name OperationProcesses
     * @request GET:/api/runtime/operations/processes
     */
    operationProcesses: (params: RequestParams = {}) =>
      this.request<ApiResponseVecOperationProcess, any>({
        path: `/api/runtime/operations/processes`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name OperationQueues
     * @request GET:/api/runtime/operations/queues
     */
    operationQueues: (
      query?: {
        /** Decision inbox scope: 'me' or 'team' (when omitted, returns legacy queue list) */
        for?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseVecOperationQueue, any>({
        path: `/api/runtime/operations/queues`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name QueryOperationRequests
     * @request POST:/api/runtime/operations/requests/query
     */
    queryOperationRequests: (
      data: QueryOperationRequests,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseOperationRequestPage, any>({
        path: `/api/runtime/operations/requests/query`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name SubmitOperationRequestsBatch
     * @request POST:/api/runtime/operations/requests/submit-batch
     */
    submitOperationRequestsBatch: (
      data: SubmitBatchRequestDto,
      params: RequestParams = {},
    ) =>
      this.request<
        ApiResponseAnswerManyResultDto,
        InputSubmissionErrorResponse
      >({
        path: `/api/runtime/operations/requests/submit-batch`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name GetOperationRequest
     * @request GET:/api/runtime/operations/requests/{requestId}
     */
    getOperationRequest: (requestId: string, params: RequestParams = {}) =>
      this.request<ApiResponseDecisionDto, ErrorResponse>({
        path: `/api/runtime/operations/requests/${requestId}`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name ListOperationViews
     * @request GET:/api/runtime/operations/views
     */
    listOperationViews: (params: RequestParams = {}) =>
      this.request<ApiResponseVecSavedOperationView, any>({
        path: `/api/runtime/operations/views`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name CreateOperationView
     * @request POST:/api/runtime/operations/views
     */
    createOperationView: (
      data: SaveOperationView,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseSavedOperationView, void>({
        path: `/api/runtime/operations/views`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name UpdateOperationView
     * @request PUT:/api/runtime/operations/views/{id}
     */
    updateOperationView: (
      id: string,
      data: SaveOperationView,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseSavedOperationView, void>({
        path: `/api/runtime/operations/views/${id}`,
        method: "PUT",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags operations-controller
     * @name DeleteOperationView
     * @request DELETE:/api/runtime/operations/views/{id}
     */
    deleteOperationView: (
      id: string,
      query: {
        /** @format int32 */
        revision: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/operations/views/${id}`,
        method: "DELETE",
        query: query,
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name GetPeople
     * @request GET:/api/runtime/people
     * @secure
     */
    getPeople: (params: RequestParams = {}) =>
      this.request<People, PlainErrorResponse>({
        path: `/api/runtime/people`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name CreateInvitations
     * @request POST:/api/runtime/people/invitations
     * @secure
     */
    createInvitations: (data: InviteRequest, params: RequestParams = {}) =>
      this.request<InviteResponse, PlainErrorResponse>({
        path: `/api/runtime/people/invitations`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name DeleteInvitation
     * @request DELETE:/api/runtime/people/invitations/{id}
     * @secure
     */
    deleteInvitation: (id: string, params: RequestParams = {}) =>
      this.request<void, PlainErrorResponse>({
        path: `/api/runtime/people/invitations/${id}`,
        method: "DELETE",
        secure: true,
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name RenewInvitation
     * @request POST:/api/runtime/people/invitations/{id}/renew
     * @secure
     */
    renewInvitation: (id: string, params: RequestParams = {}) =>
      this.request<Invitation, PlainErrorResponse>({
        path: `/api/runtime/people/invitations/${id}/renew`,
        method: "POST",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name LeaveWorkspace
     * @request POST:/api/runtime/people/leave
     * @secure
     */
    leaveWorkspace: (params: RequestParams = {}) =>
      this.request<void, PlainErrorResponse>({
        path: `/api/runtime/people/leave`,
        method: "POST",
        secure: true,
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name RemoveMember
     * @request DELETE:/api/runtime/people/{userId}
     * @secure
     */
    removeMember: (userId: string, params: RequestParams = {}) =>
      this.request<void, PlainErrorResponse>({
        path: `/api/runtime/people/${userId}`,
        method: "DELETE",
        secure: true,
        ...params,
      }),

    /**
     * No description
     *
     * @tags people-controller
     * @name SetMemberRole
     * @request PATCH:/api/runtime/people/{userId}
     * @secure
     */
    setMemberRole: (
      userId: string,
      data: SetRoleRequest,
      params: RequestParams = {},
    ) =>
      this.request<void, PlainErrorResponse>({
        path: `/api/runtime/people/${userId}`,
        method: "PATCH",
        body: data,
        secure: true,
        type: "application/json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name PermissionsHandler
     * @summary The static role → permission map runtara enforces, as JSON. Unauthenticated and tenant-independent, so a console renders exactly what runtara enforces (see `docs/users.md`).
     * @request GET:/api/runtime/permissions
     */
    permissionsHandler: (params: RequestParams = {}) =>
      this.request<PermissionsMatrixResponse, any>({
        path: `/api/runtime/permissions`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflows-controller
     * @name EvalReplHandler
     * @summary Evaluate a Runtara Lisp REPL expression, `(def ...)`, `(defn- ...)`, or inline workflow inside the tenant's isolated WASM sandbox with no durable run or approval persisted.
     * @request POST:/api/runtime/repl/eval
     */
    evalReplHandler: (data: ReplEvalRequest, params: RequestParams = {}) =>
      this.request<ReplEvalResponse, void>({
        path: `/api/runtime/repl/eval`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags runs
     * @name RunQueryHandler
     * @summary Query one workflow's runs: filter, group and aggregate them by run columns and by paths into their state, nested objects and arrays included.
     * @request POST:/api/runtime/runs/query
     */
    runQueryHandler: (data: RunQueryRequest, params: RequestParams = {}) =>
      this.request<ApiResponseRunQueryResultDto, ErrorResponse>({
        path: `/api/runtime/runs/query`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags runs
     * @name RunRemoveHandler
     * @summary Remove records of one workflow. Each label's record is gone from queries, `get-latest-run` and the label's history at once, and the next run started with the label begins a new record. Runs of the label already started, running or waiting for it, are not stopped: they run to their end, apart from the new record (`draining` counts them).
     * @request POST:/api/runtime/runs/remove
     */
    runRemoveHandler: (
      data: RemoveRecordsRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseRemoveRecordsResultDto, ErrorResponse>({
        path: `/api/runtime/runs/remove`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags runs
     * @name RunStateHandler
     * @summary The tenant's workflows, each with the state schema its runs keep: what to write `POST /api/runtime/runs/query` from.
     * @request GET:/api/runtime/runs/state
     */
    runStateHandler: (params: RequestParams = {}) =>
      this.request<ApiResponseVecWorkflowState, ErrorResponse>({
        path: `/api/runtime/runs/state`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags executions-controller
     * @name SearchHandler
     * @summary Search across spaces, workflows, connections, and runs for global search (`GET /api/runtime/search?q=`).
     * @request GET:/api/runtime/search
     */
    searchHandler: (
      query?: {
        /** Search query string (empty returns empty buckets). */
        q?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseSearchResponse, any>({
        path: `/api/runtime/search`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags signals
     * @name SubmitSignal
     * @summary Accept a response for an authorized managed request, or replay its receipt.
     * @request POST:/api/runtime/signals/{instanceId}
     */
    submitSignal: (
      instanceId: string,
      data: SubmitWorkflowActionRequest,
      params: RequestParams = {},
    ) =>
      this.request<
        ApiResponseWorkflowActionReceipt,
        InputSubmissionErrorResponse
      >({
        path: `/api/runtime/signals/${instanceId}`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name ListSpaces
     * @request GET:/api/runtime/spaces
     * @secure
     */
    listSpaces: (params: RequestParams = {}) =>
      this.request<ApiResponseSpacesResponse, ErrorResponse>({
        path: `/api/runtime/spaces`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name CreateSpace
     * @request POST:/api/runtime/spaces
     * @secure
     */
    createSpace: (data: CreateSpaceRequest, params: RequestParams = {}) =>
      this.request<ApiResponseSpace, ErrorResponse>({
        path: `/api/runtime/spaces`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name DeleteSpace
     * @request DELETE:/api/runtime/spaces/{spaceId}
     * @secure
     */
    deleteSpace: (
      spaceId: string,
      query?: {
        /** Count what would move, and change nothing. */
        dryRun?: boolean;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseSpaceRemoval, ErrorResponse>({
        path: `/api/runtime/spaces/${spaceId}`,
        method: "DELETE",
        query: query,
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name UpdateSpace
     * @request PATCH:/api/runtime/spaces/{spaceId}
     * @secure
     */
    updateSpace: (
      spaceId: string,
      data: UpdateSpaceRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseSpace, ErrorResponse>({
        path: `/api/runtime/spaces/${spaceId}`,
        method: "PATCH",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name GetSpaceAiUsage
     * @request GET:/api/runtime/spaces/{spaceId}/ai-usage
     * @secure
     */
    getSpaceAiUsage: (
      spaceId: string,
      query?: {
        /** Optional cut space ID (secondary dimension filter). */
        cut?: string;
        /** Inclusive window start timestamp (RFC 3339; defaults to 7 days before `until`). */
        since?: string;
        /** Inclusive window end timestamp (RFC 3339; defaults to now). */
        until?: string;
        /** Optional single workflow ID filter within the space. */
        workflowId?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseAiUsageRollupResponse, ErrorResponse>({
        path: `/api/runtime/spaces/${spaceId}/ai-usage`,
        method: "GET",
        query: query,
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name GetSpaceGroups
     * @request GET:/api/runtime/spaces/{spaceId}/groups
     * @secure
     */
    getSpaceGroups: (
      spaceId: string,
      query?: {
        by?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseGroupsResponse, ErrorResponse>({
        path: `/api/runtime/spaces/${spaceId}/groups`,
        method: "GET",
        query: query,
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name GetSpaceOverview
     * @request GET:/api/runtime/spaces/{spaceId}/overview
     * @secure
     */
    getSpaceOverview: (
      spaceId: string,
      query?: {
        cut?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseSpaceOverview, ErrorResponse>({
        path: `/api/runtime/spaces/${spaceId}/overview`,
        method: "GET",
        query: query,
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name GetSpaceRollup
     * @request GET:/api/runtime/spaces/{spaceId}/rollup
     * @secure
     */
    getSpaceRollup: (
      spaceId: string,
      query?: {
        cut?: string;
        children?: boolean;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseRollupResponse, ErrorResponse>({
        path: `/api/runtime/spaces/${spaceId}/rollup`,
        method: "GET",
        query: query,
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags spaces-controller
     * @name BatchCreateSpaces
     * @request POST:/api/runtime/spaces:batch
     * @secure
     */
    batchCreateSpaces: (
      data: BatchCreateSpacesRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseBatchCreateSpacesResponse, ErrorResponse>({
        path: `/api/runtime/spaces:batch`,
        method: "POST",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags onboarding-controller
     * @name ListTemplatesHandler
     * @request GET:/api/runtime/templates
     * @secure
     */
    listTemplatesHandler: (params: RequestParams = {}) =>
      this.request<ApiResponseStarterTemplatesResponse, any>({
        path: `/api/runtime/templates`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Invocation Triggers
     * @name ListInvocationTriggers
     * @summary List all invocation triggers
     * @request GET:/api/runtime/triggers
     */
    listInvocationTriggers: (params: RequestParams = {}) =>
      this.request<ApiResponseVecInvocationTrigger, void>({
        path: `/api/runtime/triggers`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Invocation Triggers
     * @name CreateInvocationTrigger
     * @summary Create a new invocation trigger
     * @request POST:/api/runtime/triggers
     */
    createInvocationTrigger: (
      data: CreateInvocationTriggerBody,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseCreateInvocationTriggerResult, void>({
        path: `/api/runtime/triggers`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Invocation Triggers
     * @name GetInvocationTrigger
     * @summary Get a single invocation trigger by ID
     * @request GET:/api/runtime/triggers/{id}
     */
    getInvocationTrigger: (id: string, params: RequestParams = {}) =>
      this.request<ApiResponseInvocationTrigger, void>({
        path: `/api/runtime/triggers/${id}`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Invocation Triggers
     * @name UpdateInvocationTrigger
     * @summary Update an invocation trigger by ID
     * @request PUT:/api/runtime/triggers/{id}
     */
    updateInvocationTrigger: (
      id: string,
      data: UpdateInvocationTriggerRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseInvocationTrigger, void>({
        path: `/api/runtime/triggers/${id}`,
        method: "PUT",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Invocation Triggers
     * @name DeleteInvocationTrigger
     * @summary Delete an invocation trigger by ID
     * @request DELETE:/api/runtime/triggers/{id}
     */
    deleteInvocationTrigger: (id: string, params: RequestParams = {}) =>
      this.request<void, void>({
        path: `/api/runtime/triggers/${id}`,
        method: "DELETE",
        ...params,
      }),

    /**
     * @description The address is the trigger's id, so the start gets a new id; the old address stops working at once. Its settings, workflow and webhook check stay as they were. Runs it started before keep naming the old id.
     *
     * @tags Invocation Triggers
     * @name ReplaceTriggerAddress
     * @summary Give a request start a new address (`POST /api/runtime/triggers/{id}/address`).
     * @request POST:/api/runtime/triggers/{id}/address
     */
    replaceTriggerAddress: (id: string, params: RequestParams = {}) =>
      this.request<ApiResponseInvocationTrigger, void>({
        path: `/api/runtime/triggers/${id}/address`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Invocation Triggers
     * @name SampleInvocationTrigger
     * @summary Send a synthetic sample event for a pending trigger (`POST /api/runtime/triggers/{id}/sample`).
     * @request POST:/api/runtime/triggers/{id}/sample
     */
    sampleInvocationTrigger: (id: string, params: RequestParams = {}) =>
      this.request<ApiResponsePendingStart, void>({
        path: `/api/runtime/triggers/${id}/sample`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags Invocation Triggers
     * @name CreateWorkflowFromTrigger
     * @summary Create a workflow from a received start trigger (`POST /api/runtime/triggers/{id}/workflow`).
     * @request POST:/api/runtime/triggers/{id}/workflow
     */
    createWorkflowFromTrigger: (
      id: string,
      data: CreateWorkflowFromTriggerRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseWorkflowFromTriggerResponse, void>({
        path: `/api/runtime/triggers/${id}/workflow`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name ListWorkflowsHandler
     * @summary List all workflows for a tenant with pagination and optional folder filtering
     * @request GET:/api/runtime/workflows
     */
    listWorkflowsHandler: (
      query?: {
        /**
         * Page number (0-based, default: 0)
         * @format int32
         */
        page?: number;
        /**
         * Page size (default: 20, max: 100)
         * @format int32
         */
        pageSize?: number;
        /**
         * Alias for pageSize (clamped 1..=200)
         * @format int32
         */
        size?: number;
        /** Filter by folder path (e.g., '/Sales/'). If not provided, returns all workflows. */
        path?: string;
        /** If true and path is provided, includes workflows in subfolders (default: false) */
        recursive?: boolean;
        /** Search workflows by name (case-insensitive substring match) */
        search?: string;
        /** Alias for search */
        q?: string;
        /** Optional view mode (`summary` returns `Page<WorkflowSummary>`) */
        view?: string;
        /** Space filter when `view=summary` */
        spaceId?: string;
        /** Cut filter when `view=summary` */
        cut?: string;
        /** Include descendant spaces when `spaceId` is set */
        deep?: boolean;
        /** Optional flag filter (`attention`) */
        flag?: string;
        /** Optional sort (`lastRun` | `name`) */
        sort?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponsePageWorkflowDto, any>({
        path: `/api/runtime/workflows`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name CreateWorkflowHandler
     * @summary Create a new workflow with auto-generated ID
     * @request POST:/api/runtime/workflows/create
     */
    createWorkflowHandler: (
      data: CreateWorkflowRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseWorkflowDto, any>({
        path: `/api/runtime/workflows/create`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name DryRunHandler
     * @summary Dry-run a workflow: compiled as deploy would compile it, every effect answered by `mocks`, nothing durable written.
     * @request POST:/api/runtime/workflows/dry-run
     */
    dryRunHandler: (data: DryRunRequest, params: RequestParams = {}) =>
      this.request<DryRunResponse, any>({
        path: `/api/runtime/workflows/dry-run`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name DryRunPrepareHandler
     * @summary Every effect a dry run of the workflow must answer, in source order, with a mock skeleton to fill in. Static: nothing runs.
     * @request POST:/api/runtime/workflows/dry-run/prepare
     */
    dryRunPrepareHandler: (
      data: DryRunPrepareRequest,
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/dry-run/prepare`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Validates the execution graph with the checks saving it applies: the runtara-workflows validation with the embedded child workflows it references (loaded from the database) and the tenant's published workflow-agents (read from its staging directory), the existence of the connections it pins, and the definition limits. Pass `workflowId` when validating a saved workflow's graph, so that a child embedding that workflow is checked against this graph, as on save.
     *
     * @tags workflow-controller
     * @name ValidateGraphHandler
     * @summary Validate graph structure
     * @request POST:/api/runtime/workflows/graph/validate
     */
    validateGraphHandler: (
      data: any,
      query?: {
        /** Id of the workflow whose graph this is */
        workflowId?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/workflows/graph/validate`,
        method: "POST",
        query: query,
        body: data,
        type: "application/json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name GetExecutionMetricsHandler
     * @summary Get execution results for a workflow instance
     * @request GET:/api/runtime/workflows/instances/{instance_id}
     */
    getExecutionMetricsHandler: (
      instanceId: string,
      query?: {
        full?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseWorkflowInstanceDto, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * @description A waiting run (parked on a timer, a signal or a restart) pauses immediately: `data.outcome` is `applied` and no timer or signal resumes it until an explicit resume. A running run pauses at its next checkpoint (`requested`). An already paused run is `unchanged`.
     *
     * @tags workflow-controller
     * @name PauseInstanceHandler
     * @summary Pause a workflow instance
     * @request POST:/api/runtime/workflows/instances/{instance_id}/pause
     */
    pauseInstanceHandler: (instanceId: string, params: RequestParams = {}) =>
      this.request<ApiResponseInstanceCommandOutcomeDto, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}/pause`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name ReplayInstanceHandler
     * @summary Replay a workflow instance with the same inputs
     * @request POST:/api/runtime/workflows/instances/{instance_id}/replay
     */
    replayInstanceHandler: (instanceId: string, params: RequestParams = {}) =>
      this.request<ApiResponseReplayInstanceResponse, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}/replay`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * @description Relaunches a suspended instance from its last checkpoint (`data.outcome` `applied`). Failed, cancelled and completed runs are not resumable (400 `Instance not resumable`); use replay to run them again.
     *
     * @tags workflow-controller
     * @name ResumeInstanceHandler
     * @summary Resume a paused workflow instance
     * @request POST:/api/runtime/workflows/instances/{instance_id}/resume
     */
    resumeInstanceHandler: (instanceId: string, params: RequestParams = {}) =>
      this.request<ApiResponseInstanceCommandOutcomeDto, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}/resume`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name RetryInstanceHandler
     * @summary Retry a failed workflow instance from a specific 1-based step number.
     * @request POST:/api/runtime/workflows/instances/{instance_id}/retry
     */
    retryInstanceHandler: (
      instanceId: string,
      data: RetryInstanceRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseWorkflowInstanceDto, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}/retry`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description `data.outcome` is `applied` when the run ended at once (a parked or queued run), `requested` when a running run stops cooperatively (forced after 5 s), and `already_terminal` when it had already finished.
     *
     * @tags workflow-controller
     * @name StopInstanceHandler
     * @summary Stop a running workflow instance
     * @request POST:/api/runtime/workflows/instances/{instance_id}/stop
     */
    stopInstanceHandler: (instanceId: string, params: RequestParams = {}) =>
      this.request<ApiResponseInstanceCommandOutcomeDto, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}/stop`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * @description Moves the run as its check allowed, given the check's `fingerprint` and the same `decisions`: it is refused if the run changed since (check it again). The run carries on from its records on its next wake, or at once where a step is to `run`.
     *
     * @tags workflow-controller
     * @name ApplyUpgradeHandler
     * @summary Move a parked run onto another version of its workflow
     * @request POST:/api/runtime/workflows/instances/{instance_id}/upgrade
     */
    applyUpgradeHandler: (
      instanceId: string,
      data: UpgradeApplyRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseUpgradeApplied, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}/upgrade`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Replays the run's own version and the target version (the one named, or the workflow's current one) against a copy of the run's records, with the clock pinned before its next wake, and compares where each parks. Nothing of the run changes. `data.verdict` is `pass`, `warn`, `decision` (a step needs `run`, `skip` or `map`: check again with `decisions`), `fail` or `refused`; `data.fingerprint` is what a move must be given.
     *
     * @tags workflow-controller
     * @name CheckUpgradeHandler
     * @summary Check whether a parked run can move onto another version of its workflow
     * @request POST:/api/runtime/workflows/instances/{instance_id}/upgrade/check
     */
    checkUpgradeHandler: (
      instanceId: string,
      data: UpgradeCheckRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseUpgradeCheck, ErrorResponse>({
        path: `/api/runtime/workflows/instances/${instanceId}/upgrade/check`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name SearchWorkflowSourceHandler
     * @summary Search the text of the tenant's workflow sources.
     * @request GET:/api/runtime/workflows/source/search
     */
    searchWorkflowSourceHandler: (
      query: {
        /** Text to find (literal unless `regex`). */
        pattern: string;
        /** Treat `pattern` as a regular expression. */
        regex?: boolean;
        /** Comma-separated workflow ids to search (default: all). */
        workflowIds?: string | null;
        /** Only workflows in this Space (and descendants if `deep` is true). */
        spaceId?: string | null;
        /** Only workflows matching this secondary-dimension cut Space. */
        cut?: string | null;
        /** Include descendant Spaces when `spaceId` is set (defaults to true when `spaceId` is omitted). */
        deep?: boolean | null;
        /** `latest` (default) or `current`. */
        version?: string | null;
        /**
         * Lines of context before and after each match (default 0, at most 10).
         * @min 0
         */
        context?: number | null;
        /**
         * Most matching lines to return (default 100, at most 500).
         * @min 0
         */
        limit?: number | null;
      },
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/source/search`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name GetWorkflowHandler
     * @summary Get a specific workflow by ID and optional version
     * @request GET:/api/runtime/workflows/{id}
     */
    getWorkflowHandler: (
      id: string,
      query?: {
        /**
         * Version number (defaults to latest)
         * @format int32
         */
        versionNumber?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseWorkflowDto, any>({
        path: `/api/runtime/workflows/${id}`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name CloneWorkflowHandler
     * @summary Clone a workflow with all its versions
     * @request POST:/api/runtime/workflows/{id}/clone
     */
    cloneWorkflowHandler: (
      id: string,
      data: CloneWorkflowRequest,
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/clone`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name DeleteWorkflowHandler
     * @summary Delete a workflow and all its versions (soft delete)
     * @request POST:/api/runtime/workflows/{id}/delete
     */
    deleteWorkflowHandler: (id: string, params: RequestParams = {}) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/delete`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * @description Returns all child workflows that this workflow depends on (via EmbedWorkflow steps). Can query all versions or a specific version.
     *
     * @tags workflow-controller
     * @name GetWorkflowDependenciesHandler
     * @summary Get all dependencies for a workflow
     * @request GET:/api/runtime/workflows/{id}/dependencies
     */
    getWorkflowDependenciesHandler: (
      id: string,
      query?: {
        /**
         * Optional version number (returns all versions if not specified)
         * @format int32
         */
        version?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<GetDependenciesResponse, void>({
        path: `/api/runtime/workflows/${id}/dependencies`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * @description Returns all parent workflows that reference this workflow in EmbedWorkflow steps. Can query all versions or a specific version.
     *
     * @tags workflow-controller
     * @name GetWorkflowDependentsHandler
     * @summary Get all parent workflows that depend on this workflow
     * @request GET:/api/runtime/workflows/{id}/dependents
     */
    getWorkflowDependentsHandler: (
      id: string,
      query?: {
        /**
         * Optional version number (returns all versions if not specified)
         * @format int32
         */
        version?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<GetDependentsResponse, void>({
        path: `/api/runtime/workflows/${id}/dependents`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name ExecuteWorkflowHandler
     * @summary Execute a workflow by scheduling it with inputs (defaults to active version)
     * @request POST:/api/runtime/workflows/{id}/execute
     */
    executeWorkflowHandler: (
      id: string,
      data: ExecuteWorkflowRequest,
      query?: {
        /**
         * Specific version to execute (defaults to current)
         * @format int32
         */
        version?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<ExecuteWorkflowResponse, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/execute`,
        method: "POST",
        query: query,
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name GetWorkflowOverviewHandler
     * @summary Get workflow overview (`GET /api/runtime/workflows/{id}/overview`, R4 compat)
     * @request GET:/api/runtime/workflows/{id}/overview
     */
    getWorkflowOverviewHandler: (id: string, params: RequestParams = {}) =>
      this.request<ApiResponseWorkflowOverviewData, any>({
        path: `/api/runtime/workflows/${id}/overview`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description Authorization: gated by `workflow:update` (tenant-wide `Allow` for Member, so no per-resource ownership check applies).
     *
     * @tags workflow-controller
     * @name UpdateWorkflowPlacementHandler
     * @summary Change a workflow's space and/or tags, validated as creating one validates them. Answers the workflow's summary, and publishes `workflow.changed` to the spaces it left and joined.
     * @request PATCH:/api/runtime/workflows/{id}/placement
     */
    updateWorkflowPlacementHandler: (
      id: string,
      data: UpdateWorkflowPlacementRequest,
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/placement`,
        method: "PATCH",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name PublishWorkflowAgentHandler
     * @summary Publish a workflow AS an agent: compile the current (or latest) version with the PublishedAgent ABI, synthesize catalog metadata from its input/output schemas, and stage both into the tenant's workflow-agent dir. Any parent workflow can then target it as `agentId: <slug>, capabilityId: "run"`.
     * @request POST:/api/runtime/workflows/{id}/publish-agent
     */
    publishWorkflowAgentHandler: (id: string, params: RequestParams = {}) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/publish-agent`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name UpdateWorkflowSlugHandler
     * @summary Update a workflow's slug — the stable capability id a workflow-as-agent exports. Identity-level write (never rides the graph-JSON path); always allowed — a parent that composed `agent-<oldslug>` keeps that pin until it recompiles.
     * @request PUT:/api/runtime/workflows/{id}/slug
     */
    updateWorkflowSlugHandler: (
      id: string,
      data: UpdateWorkflowSlugRequest,
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/slug`,
        method: "PUT",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name ReadWorkflowSourceHandler
     * @summary Read a version's Lisp source, with its checksum and where it stands.
     * @request GET:/api/runtime/workflows/{id}/source
     */
    readWorkflowSourceHandler: (
      id: string,
      query?: {
        /**
         * Version to read; the latest when absent.
         * @format int32
         */
        version?: number | null;
        /** Also return the layout sidecar's content (`layoutSidecarJson`). */
        includeSidecar?: boolean;
      },
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/source`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name SaveWorkflowSourceHandler
     * @summary Save a workflow's source: a new version when the latest is the current one, else the latest in place. The source must validate; `base` must match the version written (else `409 source_conflict` with the current source).
     * @request PUT:/api/runtime/workflows/{id}/source
     */
    saveWorkflowSourceHandler: (
      id: string,
      data: SaveSourceRequest,
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/source`,
        method: "PUT",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name UnpublishWorkflowAgentHandler
     * @summary Unpublish a workflow-agent: take the workflow's published agent out of the tenant's catalog, so no workflow can be compiled with it any more. The workflow stays, with its slug; parents that already composed the agent keep their copy, as when the workflow is deleted. Unpublishing what is not published does nothing.
     * @request POST:/api/runtime/workflows/{id}/unpublish-agent
     */
    unpublishWorkflowAgentHandler: (id: string, params: RequestParams = {}) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/unpublish-agent`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name UpdateWorkflowHandler
     * @summary Update a workflow by creating a new version
     * @request POST:/api/runtime/workflows/{id}/update
     */
    updateWorkflowHandler: (
      id: string,
      data: UpdateWorkflowRequest,
      params: RequestParams = {},
    ) =>
      this.request<any, WorkflowValidationErrorResponse>({
        path: `/api/runtime/workflows/${id}/update`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description The workflow's parked runs that are not on the version named (or its current one), in run id order, a page at a time (`nextAfter` names the next). Nothing is checked: check a run before moving it.
     *
     * @tags workflow-controller
     * @name UpgradableRunsHandler
     * @summary A workflow's parked runs that an upgrade could move
     * @request GET:/api/runtime/workflows/{id}/upgradable-runs
     */
    upgradableRunsHandler: (
      id: string,
      query?: {
        /**
         * The version they would move onto; the workflow's current version
         * where none is named.
         * @format int32
         */
        version?: number;
        /** The `nextAfter` of the page before. */
        after?: string;
        /**
         * How many runs a page lists (at most 500; 100 where none is named).
         * @format int64
         */
        limit?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseUpgradableRunsPage, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/upgradable-runs`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name ListRunUpgradesHandler
     * @summary A workflow's bulk upgrades, the latest first (at most 100)
     * @request GET:/api/runtime/workflows/{id}/upgrade-runs
     */
    listRunUpgradesHandler: (id: string, params: RequestParams = {}) =>
      this.request<ApiResponseVecUpgradeJob, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/upgrade-runs`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description Starts a bulk upgrade: the engine checks and moves each parked run of the workflow onto the version named (or its current one), a few at a time. A step that needs a decision is decided as the version's header says (`:on-upgrade :skip` or `:run`); a run any other step needs one for stays, as does a run that cannot be moved. Refused while another bulk upgrade works on the workflow, and for a version that pins its runs (`:on-upgrade :pin`).
     *
     * @tags workflow-controller
     * @name StartRunUpgradesHandler
     * @summary Move a workflow's parked runs onto a newer version, in the background
     * @request POST:/api/runtime/workflows/{id}/upgrade-runs
     */
    startRunUpgradesHandler: (
      id: string,
      data: UpgradeRunsRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseUpgradeJob, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/upgrade-runs`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description The runs it worked on come a page at a time, the latest first (`nextAfter` names the next page); `moved` keeps only the runs it moved, or only those that stay.
     *
     * @tags workflow-controller
     * @name GetRunUpgradesHandler
     * @summary A bulk upgrade of a workflow's runs, with what it did with each
     * @request GET:/api/runtime/workflows/{id}/upgrade-runs/{job_id}
     */
    getRunUpgradesHandler: (
      id: string,
      jobId: string,
      query?: {
        /** The `nextAfter` of the page before. */
        after?: string;
        /**
         * How many runs a page lists (at most 500; 200 where none is named).
         * @format int64
         */
        limit?: number;
        /** Only the runs it moved (`true`), or only those that stay (`false`). */
        moved?: boolean;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseUpgradeJobView, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/upgrade-runs/${jobId}`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name CancelRunUpgradesHandler
     * @summary Stop a bulk upgrade: the runs it moved stay moved
     * @request POST:/api/runtime/workflows/{id}/upgrade-runs/{job_id}/cancel
     */
    cancelRunUpgradesHandler: (
      id: string,
      jobId: string,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseUpgradeJobView, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/upgrade-runs/${jobId}/cancel`,
        method: "POST",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name ListWorkflowVersionsHandler
     * @summary Get all versions of a specific workflow
     * @request GET:/api/runtime/workflows/{id}/versions
     */
    listWorkflowVersionsHandler: (id: string, params: RequestParams = {}) =>
      this.request<ApiResponseVecWorkflowVersionInfoDto, any>({
        path: `/api/runtime/workflows/${id}/versions`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name CompilationProgressHandler
     * @summary Get current compilation progress for a workflow version. Reads Redis for intermediate state (queued, preparing, generating, building, composing, registering); falls through to the DB for terminal state (success or failed); returns `unknown` if neither has it. Designed for polling (~1s) from the frontend save flow.
     * @request GET:/api/runtime/workflows/{id}/versions/{version}/compilation-progress
     */
    compilationProgressHandler: (
      id: string,
      version: number,
      params: RequestParams = {},
    ) =>
      this.request<CompilationProgressResponse, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/versions/${version}/compilation-progress`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name CompileWorkflowHandler
     * @summary Compile a specific workflow by tenant ID, workflow ID, and version
     * @request POST:/api/runtime/workflows/{id}/versions/{version}/compile
     */
    compileWorkflowHandler: (
      id: string,
      version: string,
      query?: {
        /** Force deleting any existing compiled artifact before compiling. */
        forceRecompile?: boolean;
      },
      params: RequestParams = {},
    ) =>
      this.request<CompileWorkflowResponse, ErrorResponse>({
        path: `/api/runtime/workflows/${id}/versions/${version}/compile`,
        method: "POST",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name PatchVersionGraphHandler
     * @summary Patch a workflow version's execution graph in-place (no new version created)
     * @request PUT:/api/runtime/workflows/{id}/versions/{version}/graph
     */
    patchVersionGraphHandler: (
      id: string,
      version: number,
      data: UpdateWorkflowRequest,
      params: RequestParams = {},
    ) =>
      this.request<any, any>({
        path: `/api/runtime/workflows/${id}/versions/${version}/graph`,
        method: "PUT",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * @description Returns the input schema, output schema, state schema, and variables from the execution graph of a specific workflow version.
     *
     * @tags workflow-controller
     * @name GetVersionSchemasHandler
     * @summary Get schemas for a specific workflow version
     * @request GET:/api/runtime/workflows/{id}/versions/{version}/schemas
     */
    getVersionSchemasHandler: (
      id: string,
      version: number,
      params: RequestParams = {},
    ) =>
      this.request<VersionSchemasResponse, void>({
        path: `/api/runtime/workflows/${id}/versions/${version}/schemas`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags actions
     * @name ListWorkflowOpenActions
     * @request GET:/api/runtime/workflows/{workflowId}/actions
     */
    listWorkflowOpenActions: (
      workflowId: string,
      query?: {
        /** @format int32 */
        page?: number | null;
        /** @format int32 */
        size?: number | null;
      },
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseWorkflowRuntimeActionPage, void>({
        path: `/api/runtime/workflows/${workflowId}/actions`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags actions
     * @name ListWorkflowInstanceOpenActions
     * @request GET:/api/runtime/workflows/{workflowId}/instances/{instanceId}/actions
     */
    listWorkflowInstanceOpenActions: (
      workflowId: string,
      instanceId: string,
      params: RequestParams = {},
    ) =>
      this.request<void, void>({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}/actions`,
        method: "GET",
        ...params,
      }),

    /**
     * No description
     *
     * @tags actions
     * @name SubmitWorkflowAction
     * @request POST:/api/runtime/workflows/{workflowId}/instances/{instanceId}/actions/{actionId}/submit
     */
    submitWorkflowAction: (
      workflowId: string,
      instanceId: string,
      actionId: string,
      data: SubmitWorkflowActionRequest,
      params: RequestParams = {},
    ) =>
      this.request<
        ApiResponseWorkflowActionReceipt,
        InputSubmissionErrorResponse
      >({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}/actions/${actionId}/submit`,
        method: "POST",
        body: data,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags step-events
     * @name GetPendingInput
     * @summary Get authoritative pending requests, including suspended waits.
     * @request GET:/api/runtime/workflows/{workflowId}/instances/{instanceId}/pending-input
     */
    getPendingInput: (
      workflowId: string,
      instanceId: string,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponsePendingInputPage, void>({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}/pending-input`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description GET /api/runtime/workflows/{workflow_id}/instances/{instance_id}/scopes/{scope_id}/ancestors Returns the chain of parent scopes from the given scope up to the root, useful for reconstructing the call stack in hierarchical step execution (Split/While/EmbedWorkflow).
     *
     * @tags workflow-controller
     * @name GetScopeAncestors
     * @summary Handler to get ancestor scopes for a given scope ID
     * @request GET:/api/runtime/workflows/{workflowId}/instances/{instanceId}/scopes/{scopeId}/ancestors
     */
    getScopeAncestors: (
      workflowId: string,
      instanceId: string,
      scopeId: string,
      params: RequestParams = {},
    ) =>
      this.request<ScopeAncestorsResponse, any>({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}/scopes/${scopeId}/ancestors`,
        method: "GET",
        format: "json",
        ...params,
      }),

    /**
     * @description GET /api/runtime/workflows/{workflow_id}/instances/{instance_id}/step-events Retrieves debug step events from runtara-environment. Every run reports its steps.
     *
     * @tags workflow-controller
     * @name GetStepEvents
     * @summary Handler to get step events for a workflow execution
     * @request GET:/api/runtime/workflows/{workflowId}/instances/{instanceId}/step-events
     */
    getStepEvents: (
      workflowId: string,
      instanceId: string,
      query?: {
        /** Filter by event type (e.g., "custom", "started", "completed") */
        eventType?: string | null;
        /** Filter by subtype (e.g., "step_debug_start", "step_debug_end", "workflow_log") */
        subtype?: string | null;
        /**
         * Limit number of results (default: 100, max: 1000)
         * @format int32
         * @min 0
         */
        limit?: number | null;
        /**
         * Pagination offset
         * @format int32
         * @min 0
         */
        offset?: number | null;
        /**
         * Filter events created after this timestamp (ISO 8601 format)
         * @format date-time
         */
        createdAfter?: string | null;
        /**
         * Filter events created before this timestamp (ISO 8601 format)
         * @format date-time
         */
        createdBefore?: string | null;
        /** Full-text search in event payload JSON */
        payloadContains?: string | null;
        /** Filter events by scope ID (for hierarchical step events in Split/While/EmbedWorkflow) */
        scopeId?: string | null;
        /** Filter events by parent scope ID (use "null" for root-level events) */
        parentScopeId?: string | null;
        /** When true, only return events from root scopes (no parent scope) */
        rootScopesOnly?: boolean | null;
        /** Sort order for results: "asc" (oldest first) or "desc" (newest first, default) */
        sortOrder?: string | null;
      },
      params: RequestParams = {},
    ) =>
      this.request<StepEventsResponse, any>({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}/step-events`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * @description GET /api/runtime/workflows/{workflow_id}/instances/{instance_id}/steps Returns unified step records with paired start/end events. Each step appears once with its complete lifecycle information (inputs, outputs, duration, status).
     *
     * @tags workflow-controller
     * @name GetStepSummaries
     * @summary Handler to get step summaries for a workflow execution
     * @request GET:/api/runtime/workflows/{workflowId}/instances/{instanceId}/steps
     */
    getStepSummaries: (
      workflowId: string,
      instanceId: string,
      query?: {
        /**
         * Limit number of results (default: 100, max: 1000)
         * @format int32
         * @min 0
         */
        limit?: number | null;
        /**
         * Pagination offset
         * @format int32
         * @min 0
         */
        offset?: number | null;
        /** Sort order: "asc" (oldest first) or "desc" (newest first when legacy filters are set, else "asc") */
        sortOrder?: string | null;
        /**
         * Filter by status: "running", "suspended", "completed", "failed", or "not_run".
         * An unfinished step reads "suspended" while its instance is suspended
         * and takes the instance's status once the instance is terminal.
         */
        status?: string | null;
        /** Filter by step type (e.g., "Http", "Transform", "Agent") */
        stepType?: string | null;
        /** Filter by scope ID (for hierarchical steps in Split/While/EmbedWorkflow) */
        scopeId?: string | null;
        /** Filter by parent scope ID */
        parentScopeId?: string | null;
        /** When true, only return steps from root scopes (no parent) */
        rootScopesOnly?: boolean | null;
        /**
         * Comma-separated list of step IDs to restrict the result to
         * (step IDs containing commas cannot be filtered on)
         */
        stepIds?: string | null;
        /**
         * When true, emit one enriched RunStep per executed loop/split iteration
         * instead of collapsing scoped steps into a single representative row
         * (defaults to false for backwards compatibility).
         */
        expandScopes?: boolean | null;
      },
      params: RequestParams = {},
    ) =>
      this.request<StepSummariesResponse, any>({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}/steps`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name ListInstancesHandler
     * @summary List all workflow instances for a given tenant and workflow
     * @request GET:/api/runtime/workflows/{workflow_id}/instances
     */
    listInstancesHandler: (
      workflowId: string,
      query?: {
        /**
         * Page number (default: 0)
         * @format int32
         */
        page?: number;
        /**
         * Page size (default: 10)
         * @format int32
         */
        size?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<PageWorkflowInstanceHistoryDto, ErrorResponse>({
        path: `/api/runtime/workflows/${workflowId}/instances`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workflow-controller
     * @name GetInstanceHandler
     * @summary Get a workflow instance by workflow_id and instance_id with all available data
     * @request GET:/api/runtime/workflows/{workflow_id}/instances/{instance_id}
     */
    getInstanceHandler: (
      workflowId: string,
      instanceId: string,
      query?: {
        full?: string;
      },
      params: RequestParams = {},
    ) =>
      this.request<LegacyWorkflowInstanceDto, ErrorResponse>({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * @description Checkpoints come back in the store's order — `(created_at, checkpoint_id)` descending, so newest first — and `page` walks that one order rather than re-ordering the rows on the way out. Each row's `seq` is its position in that full ordered list, not in the page it happened to arrive on.
     *
     * @tags workflow-controller
     * @name ListInstanceCheckpointsHandler
     * @summary List checkpoints for a workflow instance via runtara management SDK
     * @request GET:/api/runtime/workflows/{workflow_id}/instances/{instance_id}/checkpoints
     */
    listInstanceCheckpointsHandler: (
      workflowId: string,
      instanceId: string,
      query?: {
        /**
         * Page number (default: 0)
         * @format int32
         */
        page?: number;
        /**
         * Page size (default: 20, max: 100)
         * @format int32
         */
        size?: number;
      },
      params: RequestParams = {},
    ) =>
      this.request<ListCheckpointsResponse, ErrorResponse>({
        path: `/api/runtime/workflows/${workflowId}/instances/${instanceId}/checkpoints`,
        method: "GET",
        query: query,
        format: "json",
        ...params,
      }),

    /**
     * @description Updates which version is marked as "current" for execution. Note: Requires database migration to add current_version column.
     *
     * @tags workflow-controller
     * @name SetCurrentVersionHandler
     * @summary Set the current version for a workflow
     * @request POST:/api/runtime/workflows/{workflow_id}/versions/{version_number}/set-current
     */
    setCurrentVersionHandler: (
      workflowId: string,
      versionNumber: number,
      params: RequestParams = {},
    ) =>
      this.request<void, ErrorResponse>({
        path: `/api/runtime/workflows/${workflowId}/versions/${versionNumber}/set-current`,
        method: "POST",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name GetWorkspace
     * @request GET:/api/runtime/workspace
     * @secure
     */
    getWorkspace: (params: RequestParams = {}) =>
      this.request<ApiResponseWorkspace, ErrorResponse>({
        path: `/api/runtime/workspace`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name UpdateWorkspace
     * @request PATCH:/api/runtime/workspace
     * @secure
     */
    updateWorkspace: (
      data: UpdateWorkspaceRequest,
      params: RequestParams = {},
    ) =>
      this.request<ApiResponseWorkspace, ErrorResponse>({
        path: `/api/runtime/workspace`,
        method: "PATCH",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name GetTenantBlobConfigHandler
     * @summary `GET /api/runtime/workspace/blob-storage`
     * @request GET:/api/runtime/workspace/blob-storage
     * @secure
     */
    getTenantBlobConfigHandler: (params: RequestParams = {}) =>
      this.request<TenantBlobConfigDto, ErrorResponse>({
        path: `/api/runtime/workspace/blob-storage`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name PutTenantBlobConfigHandler
     * @summary `PUT /api/runtime/workspace/blob-storage`
     * @request PUT:/api/runtime/workspace/blob-storage
     * @secure
     */
    putTenantBlobConfigHandler: (
      data: TenantBlobConfigDto,
      params: RequestParams = {},
    ) =>
      this.request<TenantBlobConfigDto, ErrorResponse>({
        path: `/api/runtime/workspace/blob-storage`,
        method: "PUT",
        body: data,
        secure: true,
        type: "application/json",
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name GetWorkspaceLimits
     * @request GET:/api/runtime/workspace/limits
     * @secure
     */
    getWorkspaceLimits: (params: RequestParams = {}) =>
      this.request<ApiResponseWorkspaceLimitsResponse, ErrorResponse>({
        path: `/api/runtime/workspace/limits`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),

    /**
     * No description
     *
     * @tags workspace-controller
     * @name GetPlatformOauthApps
     * @request GET:/api/runtime/workspace/oauth-apps
     * @secure
     */
    getPlatformOauthApps: (params: RequestParams = {}) =>
      this.request<ApiResponsePlatformOAuthAppsResponse, ErrorResponse>({
        path: `/api/runtime/workspace/oauth-apps`,
        method: "GET",
        secure: true,
        format: "json",
        ...params,
      }),
  };
  blobs = {
    /**
     * @description Serves `RUNTARA_BLOB_PREVIEW_ORIGIN` with HMAC capability-token verification on the engine and mandatory `nosniff` + `CSP: sandbox` response hardening.
     *
     * @tags blobs-controller
     * @name PreviewBlobHandler
     * @summary `GET /blobs/preview/{token}`
     * @request GET:/blobs/preview/{token}
     */
    previewBlobHandler: (token: string, params: RequestParams = {}) =>
      this.request<Blob, ErrorResponse>({
        path: `/blobs/preview/${token}`,
        method: "GET",
        ...params,
      }),
  };
  health = {
    /**
     * No description
     *
     * @tags metadata
     * @name HealthHandler
     * @summary Liveness. Public and unauthenticated, so it must not describe how the deployment is configured.
     * @request GET:/health
     */
    healthHandler: (params: RequestParams = {}) =>
      this.request<HealthResponse, any>({
        path: `/health`,
        method: "GET",
        format: "json",
        ...params,
      }),
  };
  ready = {
    /**
     * @description `/health` answers "the port is open", which stays true while the JWKS cache is empty and every authenticated request is being rejected — a server that looks healthy to anything probing it while serving nothing. This endpoint separates the two, so a monitor can tell the difference. Unauthenticated by construction: it lives on the public router, and a probe that needed a valid token could never report that tokens cannot be validated.
     *
     * @tags metadata
     * @name ReadinessHandler
     * @summary Readiness, as distinct from liveness: can this process actually validate the tokens it is about to be presented?
     * @request GET:/ready
     */
    readinessHandler: (params: RequestParams = {}) =>
      this.request<ReadinessResponse, ReadinessResponse>({
        path: `/ready`,
        method: "GET",
        format: "json",
        ...params,
      }),
  };
}
