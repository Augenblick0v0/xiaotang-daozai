window.__ModuleLoader__.load({
  id: '@daozai/deepseek-harness',
  factory() {
    const endpoint = '__DAOZAI_NAVIGATION_ENDPOINT__';
    return {
      inject: ['uiWorkspace', 'sessions'],
      apply(ctx) {
        if (!endpoint.startsWith('http://127.0.0.1:')) return;
        ctx.effect(() => {
          const stop = new AbortController();
          let timer;
          const poll = async () => {
            try {
              const reply = await fetch(endpoint, { cache: 'no-store', signal: stop.signal });
              if (reply.status === 200) {
                const { session, request_id } = await reply.json();
                if (typeof session === 'string' && typeof request_id === 'string') {
                  if (Object.hasOwn(ctx.sessions.list.getSnapshot().byId, session)) {
                    ctx.uiWorkspace.openSession(session);
                    window.focus();
                    await fetch(endpoint, { method: 'POST', signal: stop.signal,
                      body: JSON.stringify({ request_id, opened: true }) });
                  }
                }
              }
            } catch { /* 等待路由恢复。 */ }
            if (!stop.signal.aborted) timer = window.setTimeout(poll, 450);
          };
          timer = window.setTimeout(poll, 0);
          return () => { stop.abort(); window.clearTimeout(timer); };
        }, '岛仔：打开原会话');
      },
    };
  },
});
