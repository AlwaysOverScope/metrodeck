import { createApp } from 'vue';
import { createPinia } from 'pinia';
import App from './App.vue';
import { router } from './router';
import { vEdgeGuard } from './directives/edgeGuard';
import { vViewportClamp } from './directives/viewportClamp';
import { installCodeBlockCopyListener } from './utils/codeBlockCopy';
import './styles/tokens.css';
import './styles/global.css';
import './styles/mobile.css';

// Statically false in a normal build, so the import is tree-shaken out along with every fixture.
if (__AE_MOCK__) {
  const { installMockBackend } = await import('./mock/install');
  installMockBackend();
}

installCodeBlockCopyListener();

const app = createApp(App);
app.use(createPinia());
app.use(router);
app.directive('edge-guard', vEdgeGuard);
app.directive('viewport-clamp', vViewportClamp);
app.mount('#app');
