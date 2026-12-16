import { afterEach, describe, expect, it, vi } from "vitest";
import { api, PROVIDERS_TIMEOUT_MS } from "./api";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("provider discovery", () => {
  it.each([
    { response: { oidc: false, signup: false }, password: true },
    { response: { oidc: true, signup: false, password: false }, password: false },
    { response: { oidc: true, signup: false, password: true }, password: true },
  ])("normalizes $response into password=$password", async ({ response, password }) => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        new Response(JSON.stringify(response), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
      ),
    );

    await expect(api.providers()).resolves.toEqual({ ...response, password });
  });

  it("aborts a stalled request at the discovery deadline", async () => {
    vi.useFakeTimers();
    let requestSignal: AbortSignal | null | undefined;
    vi.stubGlobal(
      "fetch",
      vi.fn().mockImplementation((_input, init?: RequestInit) => {
        requestSignal = init?.signal;
        return new Promise((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => reject(new DOMException("Aborted", "AbortError")), {
            once: true,
          });
        });
      }),
    );

    const pending = api.providers();
    const rejection = expect(pending).rejects.toMatchObject({ name: "AbortError" });
    await vi.advanceTimersByTimeAsync(PROVIDERS_TIMEOUT_MS);
    await rejection;
    expect(requestSignal?.aborted).toBe(true);
  });
});
