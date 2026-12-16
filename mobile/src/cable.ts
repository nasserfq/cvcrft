import { base } from './api';
import { cableFrame, cableType, type Frame } from './parse';

// React Native's WebSocket takes headers as a third argument; the DOM typing has no slot for it.
type RNWebSocket = new (url: string, protocols: string[], options: { headers: Record<string, string> }) => WebSocket;

export type Chat = { close: () => void; isOpen: () => boolean };

// Resolves once the server confirms the subscription, so no reply is missed.
export function openChat(chatId: number, onFrame: (frame: Frame) => void): Promise<Chat> {
  const identifier = JSON.stringify({ channel: 'Coach::ChatChannel', chat_id: chatId });
  // Rails and the Rust cable unit both check Origin against the host.
  const ws = new (WebSocket as unknown as RNWebSocket)(`${base.replace(/^http/, 'ws')}/cable`, ['actioncable-v1-json'], { headers: { Origin: base } });
  let open = false;

  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      ws.close();
      reject(new Error('cable timeout'));
    }, 10000);
    const fail = () => {
      clearTimeout(timer);
      if (open) onFrame({ kind: 'error' });
      else reject(new Error('cable closed'));
      open = false;
    };
    ws.onmessage = (e) => {
      const raw = String(e.data);
      const type = cableType(raw);
      if (type === 'welcome') ws.send(JSON.stringify({ command: 'subscribe', identifier }));
      else if (type === 'confirm_subscription') {
        clearTimeout(timer);
        open = true;
        resolve({
          close: () => {
            open = false;
            ws.close();
          },
          isOpen: () => open,
        });
      } else {
        const frame = cableFrame(raw);
        if (frame?.kind === 'error' && !open) fail();
        else if (frame) onFrame(frame);
      }
    };
    ws.onerror = fail;
    ws.onclose = () => open && fail();
  });
}
