import { expect, test } from "vitest";
import { smoothRate } from "./speed.ts";

test("speed is smoothed, and survives polls without news", () => {
  let sample = smoothRate(undefined, 1000, 0);
  expect(sample.rate).toBe(0);
  sample = smoothRate(sample, 3000, 1000);
  expect(sample.rate).toBe(2000);
  expect(smoothRate(sample, 3000, 2000)).toBe(sample); // nothing new yet
  sample = smoothRate(sample, 7000, 3000);
  expect(sample.rate).toBe(2000);
  expect(smoothRate(sample, 17000, 4000).rate).toBe(2000 * 0.6 + 10000 * 0.4);
  expect(smoothRate(sample, 10, 5000).rate).toBe(0); // started over
});
