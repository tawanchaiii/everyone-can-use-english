#!/usr/bin/env node

import assert from "node:assert/strict";
import { pinyinOf } from "../src/renderer/lib/word-reading.ts";

assert.equal(pinyinOf("建议"), "jiànyì");
assert.equal(pinyinOf("银行", "zh"), "yínháng");
assert.equal(pinyinOf("行走", "zh-CN"), "xíngzǒu");
assert.equal(pinyinOf("hello"), undefined);
assert.equal(pinyinOf("hello", "en-US"), undefined);
assert.equal(pinyinOf("ありがとう"), undefined);
assert.equal(pinyinOf("漢字かな"), undefined);
assert.equal(pinyinOf("你好", "en"), undefined);
assert.equal(pinyinOf("内容，", "zh-CN"), "nèiróng");
console.log("word reading checks passed");
