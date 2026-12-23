import { describe, expect, it, vi } from "vitest";
import "../../../vitest.setup";

vi.mock("@/lib/api", () => ({ localFetch: vi.fn() }));

import { uiEventsQuery } from "./app-context-popover";

describe("clicks and typed text of a moment", () => {
	it("asks for a range that recorded times can fall into", () => {
		const query = uiEventsQuery(
			new Date("2026-06-02T14:59:45Z"),
			new Date("2026-06-02T15:00:15Z"),
			"ASC LIMIT 10",
		);
		const [, start, end] = query.match(/BETWEEN '(.+?)' AND '(.+?)'/)!;
		// Compared as text, as SQLite does.
		const isFound = (time: string) => {
			const stored = `2026-06-02T${time}.123456+00:00`;
			return stored >= start && stored <= end;
		};
		expect(isFound("15:00:00")).toBe(true);
		expect(isFound("08:00:00")).toBe(false);
		expect(isFound("15:00:20")).toBe(false);
	});
});
