import { expect, test } from "vitest";
import { defaultSelection, presets, quantOf, quantizations } from "./models.ts";

const ticked = (paths: string[]) => {
  const { preset, keep } = defaultSelection(paths);
  return [preset, paths.filter(keep)];
};

test("finds quantizations, the most useful first", () => {
  expect(quantOf("sub/Llama-3.2-3B-Instruct-Q4_K_M.gguf")).toBe("Q4_K_M");
  expect(quantOf("model-f16.gguf")).toBe("F16");
  expect(quantOf("model.gguf")).toBe("");
  expect(quantizations(["m-Q8_0.gguf", "m-Q3_K_S.gguf", "m-Q4_K_M.gguf", "m-Q8_0.gguf", "config.json"])).toEqual(
    ["Q4_K_M", "Q8_0", "Q3_K_S"]);
});

test("ticks a sensible default", () => {
  expect(ticked(["config.json", "m-Q4_K_M.gguf", "m-Q8_0.gguf"])).toEqual(["quant:Q4_K_M", ["config.json", "m-Q4_K_M.gguf"]]);
  expect(ticked(["config.json", "m-Q2_K.gguf", "m-Q8_0.gguf"])).toEqual(["configsOnly", ["config.json"]]);
  expect(ticked(["config.json", "m.safetensors", "m.bin"])).toEqual(["safetensors", ["config.json", "m.safetensors"]]);
  expect(ticked(["config.json", "m.bin"])).toEqual(["all", ["config.json", "m.bin"]]);
});

test("patterns match weights by path or file name, and keep the configs", () => {
  const paths = ["config.json", "a/m-Q5_K_M.gguf", "m[1].gguf"];
  expect(paths.filter(presets.pattern("*q5_k_m*"))).toEqual(["config.json", "a/m-Q5_K_M.gguf"]);
  expect(paths.filter(presets.pattern("m-*.gguf"))).toEqual(["config.json", "a/m-Q5_K_M.gguf"]);
  expect(paths.filter(presets.pattern("m[1].gguf"))).toEqual(["config.json", "m[1].gguf"]);
});
