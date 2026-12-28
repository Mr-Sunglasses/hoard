import { expect, test } from "vitest";
import { ago, bytes, count, duration, splitRepoId, taskName } from "./format.ts";

test("sizes", () => {
  expect([0, 0.5, 512, 2048, 548105171, 3 * 1024 ** 5].map(bytes)).toEqual(
    ["0 B", "1 B", "512 B", "2 KB", "522.7 MB", "3072.0 TB"]);
});

test("counts", () => {
  expect([null, 0, 999, 4610, 1048413].map(count)).toEqual(["–", "0", "999", "4.6k", "1M"]);
});

test("times", () => {
  const before = (seconds: number) => new Date(Date.now() - seconds * 1000).toISOString();
  expect([5, 90, 3 * 3600, 3 * 86400].map((s) => ago(before(s)))).toEqual(["just now", "1m ago", "3h ago", "3d ago"]);
  expect(ago(null)).toBe("–");
  expect([0, Infinity, 12.2, 59.7, 250, 119.7, 7260, 7199].map(duration)).toEqual(
    ["", "", "13s", "1m 0s", "4m 10s", "2m 0s", "2h 1m", "1h 59m"]);
});

test("names", () => {
  expect(splitRepoId("org/name")).toEqual(["org", "name"]);
  expect(splitRepoId("name")).toEqual(["", "name"]);
  expect([taskName("text-generation"), taskName("object-detection"), taskName(null)]).toEqual(
    ["Text generation", "object detection", ""]);
});
