import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { SSEClientTransport } from "@modelcontextprotocol/sdk/client/sse.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { ToolListChangedNotificationSchema } from "@modelcontextprotocol/sdk/types.js";
import { logInfo, logWarn, sanitizeUrlForLog } from "../log.js";
import { createDirectFetch, createNoRedirectFetch, isLoopbackUrl } from "../proxy.js";
import { VERSION } from "../version.js";
import {
  CLOSE_TIMEOUT_MS,
  STREAMABLE_MAX_RETRIES,
  closeClientWithTimeout,
  extractErrorMessage,
  isSessionExpired404,
  withTimeout,
  type ConnectedHandle,
  type UpstreamEntry,
} from "./helpers.js";

export interface ConnectionHost {
  isStopped(): boolean;
  onListChanged(entry: UpstreamEntry): Promise<void>;
}

export async function withUpstreamSessionRetry<T>(
  host: ConnectionHost,
  entry: UpstreamEntry,
  timeoutMs: number,
  signal: AbortSignal | undefined,
  op: (handle: ConnectedHandle) => Promise<T>,
): Promise<T> {
  const handle = await ensureUpstreamConnected(host, entry, timeoutMs);
  try {
    return await op(handle);
  } catch (firstErr) {
    if (!signal?.aborted && isSessionExpired404(firstErr)) {
      await resetUpstreamClientOn404(entry, handle);
      if (entry.retired || host.isStopped() || signal?.aborted) {
        throw firstErr;
      }
      const freshHandle = await ensureUpstreamConnected(host, entry, timeoutMs);
      return await op(freshHandle);
    }
    throw firstErr;
  }
}

export async function ensureUpstreamConnected(
  host: ConnectionHost,
  entry: UpstreamEntry,
  timeoutMs: number,
): Promise<ConnectedHandle> {
  if (entry.retired || host.isStopped()) {
    throw new Error(`上游 MCP "${entry.id}" 已停止`);
  }
  if (entry.client && entry.transport) {
    return { client: entry.client, transport: entry.transport };
  }
  if (entry.connectPromise) return entry.connectPromise;

  const connectAbort = new AbortController();
  entry.connectAbort = connectAbort;

  const connectWork = (async (): Promise<ConnectedHandle> => {
    const targetUrl = new URL(entry.config.url);
    const customFetch = isLoopbackUrl(targetUrl) ? createDirectFetch() : createNoRedirectFetch();
    const requestInit: RequestInit = {
      ...(entry.config.headers ? { headers: { ...entry.config.headers } } : {}),
      redirect: "error",
    };

    const transport =
      entry.config.transport === "sse"
        ? new SSEClientTransport(targetUrl, {
            fetch: customFetch,
            requestInit,
          })
        : new StreamableHTTPClientTransport(targetUrl, {
            fetch: customFetch,
            requestInit,
            reconnectionOptions: {
              maxRetries: STREAMABLE_MAX_RETRIES,
              initialReconnectionDelay: 1_000,
              maxReconnectionDelay: 30_000,
              reconnectionDelayGrowFactor: 1.5,
            },
          });

    const client = new Client({
      name: "nexus-mcp-upstream-client",
      version: VERSION,
    });

    const onAbortConnect = () => {
      void closeClientWithTimeout(client, transport, 500);
    };
    connectAbort.signal.addEventListener("abort", onAbortConnect, { once: true });

    transport.onerror = (error) => {
      if (entry.retired || host.isStopped()) return;
      const msg = extractErrorMessage(error);
      logWarn("upstream.transport_error", {
        upstream: entry.id,
        url: sanitizeUrlForLog(entry.config.url),
        err: msg,
      });
      if (/maximum reconnection attempts/i.test(msg)) {
        entry.lastError = msg;
        entry.breaker.recordFailure();
        if (entry.transport === transport) {
          entry.client = null;
          entry.transport = null;
        }
        void closeClientWithTimeout(client, transport, CLOSE_TIMEOUT_MS);
      }
    };

    transport.onclose = () => {
      if (entry.transport === transport) {
        entry.client = null;
        entry.transport = null;
      }
    };

    client.setNotificationHandler(ToolListChangedNotificationSchema, async () => {
      await host.onListChanged(entry);
    });

    try {
      await withTimeout(client.connect(transport), timeoutMs, `连接上游 ${entry.id}`);
    } catch (err) {
      await closeClientWithTimeout(client, transport, 1_000);
      throw err;
    } finally {
      connectAbort.signal.removeEventListener("abort", onAbortConnect);
      if (entry.connectAbort === connectAbort) {
        entry.connectAbort = null;
      }
    }

    if (entry.retired || host.isStopped()) {
      await closeClientWithTimeout(client, transport, 1_000);
      throw new Error(`上游 MCP "${entry.id}" 已停止`);
    }

    if (entry.client && entry.transport && entry.client !== client) {
      void closeClientWithTimeout(client, transport, 1_000);
      return { client: entry.client, transport: entry.transport };
    }

    entry.client = client;
    entry.transport = transport;
    logInfo("upstream.connected", {
      upstream: entry.id,
      transport: entry.config.transport,
      url: sanitizeUrlForLog(entry.config.url),
    });
    return { client, transport };
  })();

  entry.connectPromise = connectWork;
  try {
    return await connectWork;
  } finally {
    if (entry.connectPromise === connectWork) {
      entry.connectPromise = null;
    }
  }
}

export async function resetUpstreamClientOn404(
  entry: UpstreamEntry,
  failedHandle: ConnectedHandle,
): Promise<void> {
  if (entry.resetState?.transport === failedHandle.transport) {
    return entry.resetState.promise;
  }
  if (entry.transport !== failedHandle.transport) {
    return;
  }

  logWarn("upstream.session_expired_404", {
    upstream: entry.id,
    url: sanitizeUrlForLog(entry.config.url),
  });

  entry.client = null;
  entry.transport = null;

  const resetPromise = closeClientWithTimeout(
    failedHandle.client,
    failedHandle.transport,
    CLOSE_TIMEOUT_MS,
  ).finally(() => {
    if (entry.resetState?.promise === resetPromise) {
      entry.resetState = null;
    }
  });

  entry.resetState = {
    transport: failedHandle.transport,
    promise: resetPromise,
  };
  await resetPromise;
}
