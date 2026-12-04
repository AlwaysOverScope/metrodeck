import { createApp, createSSRApp } from "vue";
import "./styles.css";
import App from "./App.vue";

const root = document.getElementById("app");
if (root && root.firstElementChild) {
  createSSRApp(App).mount(root);
} else {
  createApp(App).mount("#app");
}
