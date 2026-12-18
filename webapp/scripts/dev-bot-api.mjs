// Dev-only Telegram Bot API stub so `cargo run` works without access to Telegram
// (sandbox, offline). Point the bot at it with TELOXIDE_API_URL=http://127.0.0.1:8081
// in ../.env. Answers the methods teloxide needs; sendMessage payloads are printed,
// so assignment/review notifications can be inspected here.
//
//   node scripts/dev-bot-api.mjs
import { createServer } from 'node:http'

const port = Number(process.env.PORT ?? 8081)
let messageId = 1

const ok = (res, result) => {
  res.writeHead(200, { 'Content-Type': 'application/json' })
  res.end(JSON.stringify({ ok: true, result }))
}

const server = createServer((req, res) => {
  let body = ''
  req.on('data', (chunk) => (body += chunk))
  req.on('end', () => {
    const method = req.url.split('/').pop().split('?')[0].toLowerCase()
    let params = {}
    try { params = JSON.parse(body || '{}') } catch {}
    switch (method) {
      case 'getme':
        return ok(res, {
          id: 999,
          is_bot: true,
          first_name: 'Dev Bot',
          username: 'dev_tutor_bot',
          can_join_groups: false,
          can_read_all_group_messages: false,
          supports_inline_queries: false,
          has_main_web_app: false,
        })
      case 'getwebhookinfo':
        return ok(res, { url: '', has_custom_certificate: false, pending_update_count: 0 })
      case 'deletewebhook':
        return ok(res, true)
      case 'setmycommands':
      case 'setchatmenubutton':
        return ok(res, true)
      case 'getupdates': {
        // Long polling: держим запрос, обновлений нет. Уважаем timeout из запроса
        // (teloxide шлёт 10 с; его HTTP-клиент обрывает запрос на 17 с).
        const hold = Math.min(Number(params.timeout) || 10, 15) * 1000
        setTimeout(() => ok(res, []), hold)
        return
      }
      case 'sendmessage':
        console.log(`[notify → ${params.chat_id}] ${params.text}`)
        if (params.reply_markup) console.log(`  buttons: ${JSON.stringify(params.reply_markup)}`)
        return ok(res, {
          message_id: messageId++,
          date: Math.floor(Date.now() / 1000),
          chat: { id: params.chat_id, type: 'private' },
          text: params.text,
        })
      default:
        console.log(`[stub] ${method} ${body.slice(0, 200)}`)
        return ok(res, true)
    }
  })
})

server.listen(port, '127.0.0.1', () => {
  console.log(`Dev Bot API stub on http://127.0.0.1:${port} (TELOXIDE_API_URL)`)
})