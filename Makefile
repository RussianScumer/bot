# Тестовый запуск веб-приложения: репетитор, ученик и родитель рядом в браузере.
# Сценарий: docs/TESTS_PLAN.md § «Dev mode in the browser».
#
# Dev-auth: подпись initData для браузера подписывается отдельным случайным dev-токеном
# из webapp/.dev-auth.local (режим 0600, git-ignored, не production TELOXIDE_TOKEN) и
# добавляется серверным прокси Vite, а не клиентским кодом. Браузерные цели требуют
# dev-токеновый бэкенд (`make dev` или `make dev-backend`); `make backend` запускает
# production Telegram по .env и dev-подпись не принимает. Устаревший
# webapp/.env.development.local удалите: Vite больше не читает .env-файлы.
#
#   make          — полный стек офлайн: заглушка Bot API, бэкенд с dev-токеном, seed,
#                   репетитор http://localhost:5173, ученик http://localhost:5174,
#                   родитель http://localhost:5175. Ctrl-C гасит все процессы.
#   make dev-backend — бэкенд с dev-токеном и заглушкой Bot API (для tutor/student/parent).
#   make backend  — только бэкенд (cargo run по .env, реальный Telegram).
#   make stub     — только заглушка Bot API (127.0.0.1:8081).
#   make seed     — dev-ученики, группа, родитель и данные (dev-бэкенд должен быть поднят).
#   make tutor    — только сторона репетитора (нужен make dev или make dev-backend).
#   make student  — только сторона ученика (нужен make dev или make dev-backend).
#   make parent   — только сторона родителя (нужен make dev или make dev-backend).
#   make test     — cargo test.
#   make restore-dev-db DB_FILE=/путь/к/снимку.db — заменить dev-базу снимком прод-базы.
#
# restore-dev-db по умолчанию восстанавливает bot.db в корне репозитория.
# Цель не читает DATABASE_URL из окружения или .env. Для отдельной dev-базы
# укажите DEV_DB=/путь. Сначала остановите dev-стек. Восстановление прервётся,
# если база открыта или рядом есть -wal/-shm/-journal. Источник открывается только на чтение и не
# меняется; прежняя dev-база сохраняется рядом как bot.db.<ГГГГММДД-ЧЧММСС>.bak,
# подмена — атомарная (os.replace).
#
# Переопределение: make dev STUDENT_PORT=5176 STUDENT_ID=900002 STUDENT_NAME=Пётр.
# Порт API 8080 фиксирован (proxy в webapp/vite.config.ts).

SHELL := /bin/bash
.DEFAULT_GOAL := dev

TUTOR_PORT ?= 5173
STUDENT_PORT ?= 5174
STUDENT_ID ?= 900001
STUDENT_NAME ?= Иван
PARENT_PORT ?= 5175
PARENT_ID ?= 900003
PARENT_NAME ?= Ольга
# Секунды ожидания готовности бэкенда перед seed (сборка уже сделана целью build).
BACKEND_TIMEOUT ?= 120
DEV_AUTH_TOKEN = $$(node --input-type=module -e "import { readDevAuth } from './webapp/scripts/dev-auth-lib.mjs'; process.stdout.write(readDevAuth('webapp/.dev-auth.local').DEV_BOT_TOKEN ?? '')")

.PHONY: dev dev-backend backend stub seed tutor student parent build test restore-dev-db

build:
	cargo build

# Бэкенд по .env как в бою: реальный Telegram. Не принимает dev-initData;
# для браузерной разработки — make dev или make dev-backend.
backend:
	cargo run

# Бэкенд для браузерной разработки: dev-токен из webapp/.dev-auth.local и заглушка
# Bot API (запускает её, если 127.0.0.1:8081 ещё не отвечает). Токен не печатается.
dev-backend: build
	@set -e; trap 'kill 0' EXIT; \
	node webapp/scripts/dev-init-data.mjs >/dev/null; \
	dev_token=$(DEV_AUTH_TOKEN); \
	test -n "$$dev_token" || { echo "Не удалось создать webapp/.dev-auth.local" >&2; exit 1; }; \
	if ! curl -sf http://127.0.0.1:8081/ >/dev/null 2>&1; then \
		node webapp/scripts/dev-bot-api.mjs & \
	fi; \
	TELOXIDE_TOKEN="$$dev_token" TELOXIDE_API_URL=http://127.0.0.1:8081 WEBAPP_URL=https://localhost:$(TUTOR_PORT) cargo run

stub:
	node webapp/scripts/dev-bot-api.mjs

# Требует поднятого бэкенда; идемпотентен.
seed:
	node webapp/scripts/dev-seed.mjs

# Сторона репетитора: обновить tutor initData (24 ч) в webapp/.dev-auth.local и поднять vite.
# Бэкенд должен быть уже поднят: make dev или make dev-backend (не make backend).
tutor:
	cd webapp && node scripts/dev-init-data.mjs >/dev/null && pnpm dev --port $(TUTOR_PORT) --strictPort

# Сторона ученика: BOT_DEV_INIT_DATA передаётся только серверному процессу Vite
# и имеет приоритет над файлом репетитора.
student:
	cd webapp && pnpm i && node scripts/dev-init-data.mjs >/dev/null && BOT_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(STUDENT_ID) "$(STUDENT_NAME)") pnpm dev --port $(STUDENT_PORT) --strictPort

# Сторона родителя: BOT_DEV_INIT_DATA родителя передаётся только серверному Vite.
parent:
	cd webapp && pnpm i && node scripts/dev-init-data.mjs >/dev/null && BOT_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(PARENT_ID) "$(PARENT_NAME)") pnpm dev --port $(PARENT_PORT) --strictPort

test:
	cargo test

# Восстановление dev-базы из снимка прод-базы: bot.db в корне репозитория
# (или DEV_DB=/путь). Остановите dev-стек: бот держит базу, sidecar-файлы
# -wal/-shm/-journal рядом с ней означают, что база ещё используется.
restore-dev-db:
	@: "$${DB_FILE:?usage: make restore-dev-db DB_FILE=/path/to/snapshot.db}"
	python3 scripts/restore-dev-db.py "$$DB_FILE"

# Полный стек офлайн. Один shell: set -e прерывает рецепт при ошибке,
# trap 'kill 0' EXIT гасит всю группу процессов (Ctrl-C, ошибка, таймаут),
# чтобы ничего не оставалось висеть.
dev: build
	@set -e; trap 'kill 0' EXIT; \
	node webapp/scripts/dev-init-data.mjs >/dev/null; \
	dev_token=$(DEV_AUTH_TOKEN); \
	test -n "$$dev_token" || { echo "Не удалось создать webapp/.dev-auth.local" >&2; exit 1; }; \
	node webapp/scripts/dev-bot-api.mjs & \
	TELOXIDE_TOKEN="$$dev_token" TELOXIDE_API_URL=http://127.0.0.1:8081 WEBAPP_URL=https://localhost:$(TUTOR_PORT) cargo run & \
	i=0; \
	until curl -sf http://localhost:8080/api/auth/info >/dev/null 2>&1; do \
		i=$$((i+1)); \
		if [ $$i -ge $(BACKEND_TIMEOUT) ]; then \
			echo "Бэкенд не ответил за $(BACKEND_TIMEOUT) с — смотри лог выше" >&2; \
			exit 1; \
		fi; \
		sleep 1; \
	done; \
	node webapp/scripts/dev-seed.mjs; \
	(cd webapp && pnpm dev --port $(TUTOR_PORT) --strictPort) & \
	(cd webapp && BOT_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(STUDENT_ID) "$(STUDENT_NAME)") pnpm dev --port $(STUDENT_PORT) --strictPort) & \
	(cd webapp && BOT_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(PARENT_ID) "$(PARENT_NAME)") pnpm dev --port $(PARENT_PORT) --strictPort) & \
	wait
