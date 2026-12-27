import { initLanguage } from './lib/i18n';
import React from 'react';
import ReactDOM from 'react-dom/client';
import { StorageStartup } from './components/StorageStartup';
import { storageReady } from './lib/tauri';
import { App } from './App';
import '@fontsource-variable/geist';
import '@fontsource-variable/geist-mono';
import './index.css';

document.addEventListener('contextmenu', e => e.preventDefault());

const root = ReactDOM.createRoot(document.getElementById('root')!);
function showApp() {
  root.render(<React.StrictMode><App /></React.StrictMode>);
}

root.render(<StorageStartup />);
void storageReady().then(async (notice) => {
  await initLanguage();
  if (notice) root.render(<StorageStartup notice={notice} onContinue={showApp} />);
  else showApp();
}).catch((error: unknown) => root.render(<StorageStartup failure={String(error)} />));
