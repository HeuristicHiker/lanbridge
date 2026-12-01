import { mount } from 'svelte';

// Bundled by the build; the app never loads fonts from the network.
import '@fontsource/ibm-plex-sans-condensed/latin-400.css';
import '@fontsource/ibm-plex-sans-condensed/latin-ext-400.css';
import '@fontsource/ibm-plex-sans-condensed/latin-500.css';
import '@fontsource/ibm-plex-sans-condensed/latin-ext-500.css';
import '@fontsource/ibm-plex-sans-condensed/latin-600.css';
import '@fontsource/ibm-plex-sans-condensed/latin-ext-600.css';
import '@fontsource/cormorant-upright/latin-500.css';
import '@fontsource/cormorant-upright/latin-ext-500.css';

import './app.css';
import App from './App.svelte';

// In `npm run dev` outside the Tauri shell, stand in for the backend so the
// UI can be worked on in a browser. Dropped from production builds.
const ready =
  import.meta.env.DEV && !('__TAURI_INTERNALS__' in window)
    ? import('./lib/dev-mock').then((mock) => mock.install())
    : Promise.resolve();

ready.then(() => mount(App, { target: document.getElementById('app')! }));
