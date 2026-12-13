export function buildWsUrl(pathWithQuery) {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${proto}//${window.location.host}${pathWithQuery}`;
}

export function connectEventsSocket(onEvent, onStatusChange) {
  let ws = null;
  let closed = false;
  let attempt = 0;
  let retryTimer = null;

  const scheduleReconnect = () => {
    if (closed) return;
    const delayMs = Math.min(15000, 1000 * Math.pow(2, Math.min(attempt, 4)));
    attempt += 1;
    retryTimer = setTimeout(open, delayMs);
  };

  const open = () => {
    if (closed) return;
    try {
      ws = new WebSocket(buildWsUrl('/api/v1/ws/events'));
      ws.onopen = () => {
        attempt = 0;
        if (onStatusChange) onStatusChange(true);
      };
      ws.onmessage = (ev) => {
        try {
          const parsed = JSON.parse(ev.data);
          if (onEvent) onEvent(parsed);
        } catch {
        }
      };
      ws.onerror = () => {
        ws?.close();
      };
      ws.onclose = () => {
        if (onStatusChange) onStatusChange(false);
        scheduleReconnect();
      };
    } catch {
      scheduleReconnect();
    }
  };

  open();

  return () => {
    closed = true;
    if (retryTimer) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
    try {
      if (ws) {
        ws.onopen = null;
        ws.onmessage = null;
        ws.onerror = null;
        ws.onclose = null;
        ws.close();
        ws = null;
      }
    } catch {
    }
  };
}
