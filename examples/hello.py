"""Minimal Phase 2 Sadeh example (Express-style API, zero decorators)."""

from sadeh import App, Router
from sadeh.middleware import cors, json_parser, logger

app = App()

app.use(cors())
app.use(json_parser(limit="10MB"))
app.use(logger(format="dev"))


def get_users(req, res):
    res.json([{"id": 1, "name": "Arshia"}])


def create_user(req, res):
    res.status(201).json({"message": "User created", "data": req.body})


async def get_user(req, res):
    res.json({"id": req.params["id"], "query": req.query})


users = Router()
users.get("/", get_users)
users.get("/:id", get_user)
users.post("/", create_user)

app.use("/api/users", users)

if __name__ == "__main__":
    app.listen(3000)
