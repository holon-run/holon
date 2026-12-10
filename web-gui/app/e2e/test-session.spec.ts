import { expect, test, type Route } from "@playwright/test";

import { fetchJsonRoute, withRouteTeardown } from "./test-session";

function routeDouble({
  read = async () => ({ value: "upstream" }),
  fulfill = async () => {},
  resume = async () => {},
}: {
  read?: () => Promise<unknown>;
  fulfill?: () => Promise<void>;
  resume?: () => Promise<void>;
} = {}) {
  const calls: string[] = [];
  const route = {
    fetch: async () => ({ json: read, status: () => 200 }),
    fulfill: async () => { calls.push("fulfill"); await fulfill(); },
    continue: async () => { calls.push("continue"); await resume(); },
  } as unknown as Route;
  return { route, calls };
}

test("a disposed response settles without trying to rewrite the fixture", async () => {
  const { route, calls } = routeDouble({
    read: async () => { throw new Error("apiResponse.json: Response has been disposed"); },
  });
  expect(await fetchJsonRoute(route, () => { throw new Error("unexpected rewrite"); })).toBe(false);
  expect(calls).toEqual(["continue"]);
});

test("a closed route can already be handled when cleanup runs", async () => {
  const { route, calls } = routeDouble({
    resume: async () => { throw new Error("route.continue: Route is already handled!"); },
  });
  await withRouteTeardown(route, async () => {
    throw new Error("route.fulfill: Target page, context or browser has been closed");
  });
  expect(calls).toEqual(["continue"]);
});

test("JSON parse, fixture, and unrelated route errors still fail", async () => {
  const parseError = new SyntaxError("invalid upstream JSON");
  const badJson = routeDouble({ read: async () => { throw parseError; } });
  await expect(fetchJsonRoute(badJson.route, (value) => value)).rejects.toBe(parseError);
  expect(badJson.calls).toEqual([]);

  const fixture = routeDouble();
  const fixtureError = new Error("Response has been disposed");
  await expect(fetchJsonRoute(fixture.route, () => { throw fixtureError; })).rejects.toBe(fixtureError);
  expect(fixture.calls).toEqual([]);

  const fulfillError = new Error("route.fulfill: invalid response headers");
  const badFulfill = routeDouble({ fulfill: async () => { throw fulfillError; } });
  await expect(fetchJsonRoute(badFulfill.route, (value) => value)).rejects.toBe(fulfillError);
  expect(badFulfill.calls).toEqual(["fulfill"]);
});
