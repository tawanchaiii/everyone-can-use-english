#!/usr/bin/env node

import assert from "node:assert/strict";
import { wordReading } from "../src/renderer/lib/word-reading.ts";

assert.equal(wordReading("建议", "tɕjɛn˥˩ i˥˩"), "jiànyì");
assert.equal(wordReading("银行", undefined, "zh"), "yínháng");
assert.equal(wordReading("行走", undefined, "zh-CN"), "xíngzǒu");
assert.equal(wordReading("hello", "həˈloʊ"), "həˈloʊ");
assert.equal(wordReading("hello", "həˈloʊ", "en-US"), "həˈloʊ");
assert.equal(wordReading("ありがとう", "aɾigatoː"), "aɾigatoː");
assert.equal(wordReading("漢字かな", "x"), "x");
assert.equal(wordReading("你好", "x", "en"), "x");
console.log("word reading checks passed");
