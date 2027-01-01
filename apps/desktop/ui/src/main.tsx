import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { getBridge } from './bridge';
import { ConfirmProvider, ToastProvider } from './components';
import { applyTheme, loadTheme } from './state/theme';
import './styles/index.css';

const rootElement = document.getElementById('root');
if (!rootElement) {
  throw new Error('index.html has no #root element');
}

const { bridge, isMock } = await getBridge();
// Before the first render, so no theme flash.
applyTheme(await loadTheme(bridge));

createRoot(rootElement).render(
  <StrictMode>
    <ToastProvider>
      <ConfirmProvider>
        <App bridge={bridge} isMock={isMock} />
      </ConfirmProvider>
    </ToastProvider>
  </StrictMode>,
);
