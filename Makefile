# Тестовый запуск веб-приложения: репетитор, ученик и родитель рядом в браузере.
# Сценарий: docs/TESTS_PLAN.md § «Dev mode in the browser».
#
#   make          — полный стек офлайн: заглушка Bot API, бэкенд, seed,
#                   репетитор http://localhost:5173, ученик http://localhost:5174,
#                   родитель http://localhost:5175. Ctrl-C гасит все процессы.
#   make backend  — только бэкенд (cargo run по .env, реальный Telegram).
#   make stub     — только заглушка Bot API (127.0.0.1:8081).
#   make seed     — dev-ученики, группа, родитель и данные (бэкенд должен быть поднят).
#   make tutor    — только сторона репетитора (бэкенд должен быть поднят).
#   make student  — только сторона ученика (бэкенд должен быть поднят).
#   make parent   — только сторона родителя (бэкенд должен быть поднят).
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

.PHONY: dev backend stub seed tutor student parent build test restore-dev-db

build:
	cargo build

# Бэкенд по .env как в бою: реальный Telegram. Для офлайн-разработки — make dev.
backend:
	cargo run

stub:
	node webapp/scripts/dev-bot-api.mjs

# Требует поднятого бэкенда; идемпотентен.
seed:
	node webapp/scripts/dev-seed.mjs

# Сторона репетитора: подписать initData за ADMIN_ID (24 ч) и поднять vite.
# Бэкенд должен быть уже поднят (make backend или make dev).
tutor:
	cd webapp && pnpm dev:auth && pnpm dev --port $(TUTOR_PORT) --strictPort

# Сторона ученика: initData печатается в env процесса и имеет приоритет
# над webapp/.env.development.local репетитора.
student:
	cd webapp && pnpm i && VITE_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(STUDENT_ID) "$(STUDENT_NAME)") pnpm dev --port $(STUDENT_PORT) --strictPort

# Сторона родителя: initData родителя печатается в env процесса, как у ученика.
parent:
	cd webapp && pnpm i && VITE_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(PARENT_ID) "$(PARENT_NAME)") pnpm dev --port $(PARENT_PORT) --strictPort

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
	node webapp/scripts/dev-bot-api.mjs & \
	TELOXIDE_API_URL=http://127.0.0.1:8081 WEBAPP_URL=https://localhost:$(TUTOR_PORT) cargo run & \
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
	(cd webapp && pnpm dev:auth && pnpm dev --port $(TUTOR_PORT) --strictPort) & \
	(cd webapp && VITE_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(STUDENT_ID) "$(STUDENT_NAME)") pnpm dev --port $(STUDENT_PORT) --strictPort) & \
	(cd webapp && VITE_DEV_INIT_DATA=$$(node scripts/dev-init-data.mjs --print $(PARENT_ID) "$(PARENT_NAME)") pnpm dev --port $(PARENT_PORT) --strictPort) & \
	wait
