import { render } from 'preact';
import './style.css';
import { App } from './app.jsx';
import { locale } from './state/appStore.js';
import { ensureLocaleLoaded } from './utils/i18n.js';

ensureLocaleLoaded(locale.value).finally(() => {
  render(<App />, document.getElementById('app'));
});
