import { logFront } from "@my-tauri-plugins/plugin-logs";

const TOAST_DURATION = 5000;

export function showToast(message: string, type: 'error' | 'success' | 'info' = 'error') {
  const container = document.getElementById('toast-container');
  if (!container) return;

  const toast = document.createElement('div');
  toast.className = `toast toast-${type}`;
  const text = document.createElement('span');
  text.className = 'toast-text';
  text.textContent = message;
  const close = document.createElement('button');
  close.type = 'button';
  close.className = 'toast-close';
  // Знак рисуется CSS-псевдоэлементом: textContent тоста обязан оставаться
  // только сообщением (тест проверяет это как контракт).
  close.setAttribute('aria-label', 'Закрыть уведомление');
  toast.append(text, close);

  container.appendChild(toast);

  const remove = () => {
    toast.classList.remove('toast-show');
    toast.classList.add('toast-hide');
    setTimeout(() => {
      if (toast.parentNode) toast.parentNode.removeChild(toast);
    }, 400);
  };
  close.addEventListener('click', remove);

  if (type === "error") {
    logFront(`❌ ${message}`);
  }

  // Анимация появления
  requestAnimationFrame(() => {
    toast.classList.add('toast-show');
  });

  // Автоудаление через 5 секунд
  setTimeout(remove, TOAST_DURATION);
}