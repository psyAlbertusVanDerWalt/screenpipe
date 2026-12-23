import { describe, expect, it, vi } from "vitest";
import "../../../vitest.setup";
import { renderHook, waitFor } from "@testing-library/react";

const { localFetch } = vi.hoisted(() => ({
  localFetch: vi.fn(async (_path: string, _init: RequestInit) => ({
    ok: true,
    json: async () => [],
  })),
}));
vi.mock("@/lib/api", () => ({ localFetch }));

import { useAppWindowTree, useSqlAutocomplete } from "../use-sql-autocomplete";

describe("app and window suggestions", () => {
  // A function around the column hides it from its index: every frame is read.
  it("ask for the last week in a way that can use the time index", async () => {
    for (const type of ["app", "window", "url"] as const) {
      renderHook(() => useSqlAutocomplete(type));
    }
    renderHook(() => useAppWindowTree());
    await waitFor(() => expect(localFetch).toHaveBeenCalledTimes(4));
    for (const [, init] of localFetch.mock.calls) {
      const { query } = JSON.parse(String(init.body));
      expect(query).toContain("timestamp > strftime('%Y-%m-%dT%H:%M:%S'");
      expect(query).not.toContain("datetime(");
    }
  });
});
