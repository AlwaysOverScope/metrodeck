import { createApp } from 'vue';
import DesignApp from './DesignApp.vue';
import '@/styles/tokens.css';
import '@/styles/global.css';
import './design-lab.css';

createApp(DesignApp).mount('#design-root');
