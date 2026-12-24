import { test, expect } from "@playwright/test";
import { build } from "vite";
import { dirname, join } from "node:path";

test.use({
  launchOptions: {
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  },
});
test("Peer review page requires separate confirmation and forwards exact reviewed signature", async ({
  page,
}) => {
  const entry = join(import.meta.dirname, "peer-review-fixture.jsx");
  const [bundle] = await build({
    configFile: false,
    root: dirname(import.meta.dirname),
    resolve: { dedupe: ["react", "react-dom"] },
    define: { "process.env.NODE_ENV": JSON.stringify("production") },
    logLevel: "error",
    build: {
      write: false,
      lib: { entry, name: "PeerFixture", formats: ["iife"] },
    },
    plugins: [
      {
        name: "peer-fixture",
        resolveId: (id) => (id === entry ? id : null),
        load: (id) =>
          id === entry
            ? `
import React from "react";
import {createRoot} from "react-dom/client";
import {PeerReviewPane} from "../src/settings/PeerReviewPane";
window.isTauri=true; window.calls=[]; let rows=[];
window.__TAURI_INTERNALS__={invoke:async(name,{method,params})=>{
 window.calls.push({name,method,params});
 if(method==="state") return {enabled:true,local_host:"mac",local_alias:"review",peer_host:"windows",peer_alias:"review",rows:structuredClone(rows)};
 if(method==="stage") rows=[{direction:"outbound",status:"pending",envelope:{msg_id:"fixture-id",sig:"fixture-sig",text:params.text,from_host:"mac",from_alias:"review",to_host:"windows",to_alias:"review",reply_to:null,expires_at_ms:123}}];
 if(method==="publish") rows[0].status="queued";
 return {};
}};
createRoot(document.body).render(<PeerReviewPane snapshot={{settings:{}}}/>);
`
            : null,
      },
    ],
  });
  await page.setContent("<!doctype html><body></body>");
  await page.addScriptTag({ content: bundle.output[0].code });
  const btn = (name) => page.getByRole("button", { name, exact: true });
  await expect(page.getByText("Disabled by default")).toBeVisible();
  expect(await page.evaluate(() => window.calls)).toEqual([]);
  await btn("Refresh").click();
  await page.getByRole("textbox", { name: "Message text" }).fill("hello peer");
  await btn("Prepare").click();
  await btn("Review").click();
  await expect(
    page.getByText("Confirm publishing this exact message"),
  ).toBeVisible();
  expect(
    await page.evaluate(() => window.calls.some((c) => c.method === "publish")),
  ).toBe(false);
  await btn("Cancel").click();
  await btn("Review").click();
  await btn("Publish reviewed message").click();
  await expect(page.getByText("queued", { exact: true })).toBeVisible();
  expect(
    await page.evaluate(() =>
      window.calls.filter((c) => c.method === "publish"),
    ),
  ).toEqual([
    {
      name: "native_peer_review",
      method: "publish",
      params: { id: "fixture-id", sig: "fixture-sig" },
    },
  ]);
});
