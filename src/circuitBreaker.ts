export type CircuitState = "closed" | "open" | "half-open";

export type UpstreamHealthState = "ready" | "degraded" | "open" | "disconnected";

export interface CircuitBreakerOptions {
  /** 连续失败达到此阈值进入 open，默认 3 */
  failureThreshold?: number;
  /** open 态冷却时长（毫秒），到期后进入 half-open 试探，默认 30_000 */
  cooldownMs?: number;
  /** 可注入时钟（默认 Date.now） */
  now?: () => number;
}

export interface CircuitBreakerSnapshot {
  state: CircuitState;
  consecutiveFailures: number;
  openedAt: number | null;
  probeInFlight: boolean;
}

export interface CircuitGateResult {
  allowed: boolean;
  isProbe: boolean;
}

/** 纯逻辑三态熔断器（无 I/O）：支持可注入时钟与 half-open 单探针门控 */
export class CircuitBreaker {
  private readonly failureThreshold: number;
  private readonly cooldownMs: number;
  private readonly now: () => number;

  private state: CircuitState = "closed";
  private consecutiveFailures = 0;
  private openedAt: number | null = null;
  private probeInFlight = false;

  constructor(options: CircuitBreakerOptions = {}) {
    this.failureThreshold = options.failureThreshold ?? 3;
    this.cooldownMs = options.cooldownMs ?? 30_000;
    this.now = options.now ?? Date.now;
  }

  /** 判断当前请求是否允许放行；half-open 仅允许首个请求原子获取探针资格 */
  canExecute(): CircuitGateResult {
    if (this.state === "closed") {
      return { allowed: true, isProbe: false };
    }
    if (this.state === "open") {
      if (this.openedAt !== null && this.now() - this.openedAt >= this.cooldownMs) {
        this.state = "half-open";
        this.probeInFlight = true;
        return { allowed: true, isProbe: true };
      }
      return { allowed: false, isProbe: false };
    }
    // half-open
    if (!this.probeInFlight) {
      this.probeInFlight = true;
      return { allowed: true, isProbe: true };
    }
    return { allowed: false, isProbe: false };
  }

  recordSuccess(): void {
    this.state = "closed";
    this.consecutiveFailures = 0;
    this.openedAt = null;
    this.probeInFlight = false;
  }

  recordFailure(): void {
    if (this.state === "half-open") {
      this.state = "open";
      this.openedAt = this.now();
      this.probeInFlight = false;
      this.consecutiveFailures = Math.max(this.consecutiveFailures + 1, this.failureThreshold);
      return;
    }
    if (this.state === "closed") {
      this.consecutiveFailures += 1;
      if (this.consecutiveFailures >= this.failureThreshold) {
        this.state = "open";
        this.openedAt = this.now();
        this.probeInFlight = false;
      }
      return;
    }
    // open
    this.openedAt = this.now();
    this.probeInFlight = false;
  }

  /** 调用方主动取消（如 AbortSignal）时释放半开探针占位，不计为上游故障 */
  releaseProbe(): void {
    if (this.state === "half-open") {
      this.probeInFlight = false;
    }
  }

  reset(): void {
    this.state = "closed";
    this.consecutiveFailures = 0;
    this.openedAt = null;
    this.probeInFlight = false;
  }

  snapshot(): CircuitBreakerSnapshot {
    return {
      state: this.state,
      consecutiveFailures: this.consecutiveFailures,
      openedAt: this.openedAt,
      probeInFlight: this.probeInFlight,
    };
  }

  /** 对外暴露健康态：degraded 覆盖 closed 且 consecutiveFailures > 0 或 half-open */
  healthState(connected: boolean): UpstreamHealthState {
    if (this.state === "open") return "open";
    if (this.state === "half-open") return "degraded";
    if (this.consecutiveFailures > 0) return "degraded";
    return connected ? "ready" : "disconnected";
  }
}
