import { describe, expect, it } from "vitest";
import { CircuitBreaker } from "../src/circuitBreaker.js";

describe("CircuitBreaker 三态熔断与单探针门控", () => {
  it("初始为 closed；连错 3 次进入 open；30s 冷却期内快速失败；到期进入 half-open 且仅允许单探针通过", () => {
    let now = 1_000;
    const breaker = new CircuitBreaker({
      failureThreshold: 3,
      cooldownMs: 30_000,
      now: () => now,
    });

    expect(breaker.snapshot()).toEqual({
      state: "closed",
      consecutiveFailures: 0,
      openedAt: null,
      probeInFlight: false,
    });
    expect(breaker.healthState(false)).toBe("disconnected");
    expect(breaker.healthState(true)).toBe("ready");

    // 第 1、2 次失败仍为 closed，但健康态降级为 degraded
    expect(breaker.canExecute()).toEqual({ allowed: true, isProbe: false });
    breaker.recordFailure();
    expect(breaker.snapshot().state).toBe("closed");
    expect(breaker.snapshot().consecutiveFailures).toBe(1);
    expect(breaker.healthState(true)).toBe("degraded");

    breaker.recordFailure();
    expect(breaker.snapshot().state).toBe("closed");
    expect(breaker.snapshot().consecutiveFailures).toBe(2);

    // 第 3 次失败进入 open
    breaker.recordFailure();
    expect(breaker.snapshot().state).toBe("open");
    expect(breaker.snapshot().openedAt).toBe(1_000);
    expect(breaker.healthState(true)).toBe("open");

    // 冷却期未满（29_999ms）快速失败
    now = 30_999;
    expect(breaker.canExecute()).toEqual({ allowed: false, isProbe: false });

    // 冷却期满（30_000ms），首个请求原子获取探针资格，其余并发快速失败
    now = 31_000;
    expect(breaker.canExecute()).toEqual({ allowed: true, isProbe: true });
    expect(breaker.snapshot().state).toBe("half-open");
    expect(breaker.snapshot().probeInFlight).toBe(true);
    expect(breaker.healthState(true)).toBe("degraded");

    // 并发第二个请求被门控拒绝
    expect(breaker.canExecute()).toEqual({ allowed: false, isProbe: false });

    // 探针成功 1 次即恢复 closed
    breaker.recordSuccess();
    expect(breaker.snapshot()).toEqual({
      state: "closed",
      consecutiveFailures: 0,
      openedAt: null,
      probeInFlight: false,
    });
    expect(breaker.healthState(true)).toBe("ready");
  });

  it("half-open 探针失败立即回到 open 并重置 30s 冷却", () => {
    let now = 10_000;
    const breaker = new CircuitBreaker({
      failureThreshold: 3,
      cooldownMs: 30_000,
      now: () => now,
    });

    breaker.recordFailure();
    breaker.recordFailure();
    breaker.recordFailure();
    expect(breaker.snapshot().state).toBe("open");

    now = 40_000;
    expect(breaker.canExecute()).toEqual({ allowed: true, isProbe: true });

    // 探针失败，立即回 open 且 openedAt 重置为 40_500
    now = 40_500;
    breaker.recordFailure();
    expect(breaker.snapshot().state).toBe("open");
    expect(breaker.snapshot().openedAt).toBe(40_500);
    expect(breaker.snapshot().probeInFlight).toBe(false);

    // 未满新 30s 冷却期拒绝
    now = 70_499;
    expect(breaker.canExecute()).toEqual({ allowed: false, isProbe: false });

    // 满新 30s 冷却期允许再次试探
    now = 70_500;
    expect(breaker.canExecute()).toEqual({ allowed: true, isProbe: true });
  });

  it("客户端主动取消探针时释放 probeInFlight 而不误记失败，reset 恢复初始态", () => {
    let now = 0;
    const breaker = new CircuitBreaker({
      failureThreshold: 3,
      cooldownMs: 30_000,
      now: () => now,
    });

    breaker.recordFailure();
    breaker.recordFailure();
    breaker.recordFailure();

    now = 30_000;
    expect(breaker.canExecute()).toEqual({ allowed: true, isProbe: true });
    breaker.releaseProbe();
    expect(breaker.snapshot().state).toBe("half-open");
    expect(breaker.snapshot().probeInFlight).toBe(false);

    // 释放后下一个请求可以再次获取探针
    expect(breaker.canExecute()).toEqual({ allowed: true, isProbe: true });

    // 幂等与非 half-open 态调用 releaseProbe 保持安全无副作用
    breaker.releaseProbe();
    breaker.releaseProbe();
    expect(breaker.snapshot().probeInFlight).toBe(false);
    expect(breaker.snapshot().openedAt).toBe(0);

    // reset 恢复初始 closed 态，closed 态下 releaseProbe 为空操作
    breaker.reset();
    breaker.releaseProbe();
    expect(breaker.snapshot()).toEqual({
      state: "closed",
      consecutiveFailures: 0,
      openedAt: null,
      probeInFlight: false,
    });
  });
});
