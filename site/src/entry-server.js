import { createSSRApp } from "vue";
import { renderToString } from "vue/server-renderer";
import App from "./App.vue";
import { FAQ_ITEMS } from "./data/faq.js";
import { PRIVACY_POLICY, TERMS_OF_SERVICE } from "./data/legal.js";

export async function render(initialPath = "/") {
  const app = createSSRApp(App, { initialPath });
  const html = await renderToString(app);
  return {
    html,
    faqItems: FAQ_ITEMS,
    legalDocs: {
      "/privacy": PRIVACY_POLICY,
      "/terms": TERMS_OF_SERVICE,
    },
  };
}
