"""Fetches every recipe and reports what the responses hold. See run.sh."""
import base64
import json
import os
import sys
import time
import urllib.error
import urllib.request
from collections import Counter, defaultdict

API = os.environ.get("SPIKE_API", "https://eu.api.blizzard.com")
OAUTH = os.environ.get("SPIKE_OAUTH", "https://oauth.battle.net/token")
PAUSE = 0.04  # at most 25 requests a second
client, out = sys.argv[1], sys.argv[2]
secret = sys.stdin.read().strip()
failed = []


def token():
    request = urllib.request.Request(OAUTH, data=b"grant_type=client_credentials")
    pair = base64.b64encode(f"{client}:{secret}".encode()).decode()
    request.add_header("Authorization", "Basic " + pair)
    with urllib.request.urlopen(request, timeout=30) as answer:
        return json.load(answer)["access_token"]


TOKEN = token()


def get(path):
    url = f"{API}{path}?namespace=static-eu&locale=en_GB"
    status = None
    for attempt in range(4):
        time.sleep(PAUSE if attempt == 0 else 5 * attempt)
        request = urllib.request.Request(url, headers={"Authorization": "Bearer " + TOKEN})
        try:
            with urllib.request.urlopen(request, timeout=30) as answer:
                return json.load(answer)
        except urllib.error.HTTPError as error:
            status = error.code
            if status == 404:
                break
        except OSError as error:
            status = type(error).__name__
    failed.append((path, status))
    return None


def plain(value):
    """The body without links, to read more easily."""
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items() if k not in ("_links", "key", "media")}
    if isinstance(value, list):
        return [plain(v) for v in value]
    return value


def compact(value, limit=2500):
    text = json.dumps(plain(value), ensure_ascii=False)
    return text if len(text) <= limit else text[:limit] + " …cut"


items_by_name = defaultdict(list)
item_keys, crafting_keys, craft_samples = Counter(), Counter(), []
bodies = {}
with open(f"{out}/items.jsonl", encoding="utf-8") as lines:
    for line in lines:
        row = json.loads(line)
        body = json.loads(row["body"]) if isinstance(row["body"], str) else row["body"]
        bodies[row["item"]] = body
        items_by_name[body.get("name")].append(row["item"])
        item_keys.update(body.keys())
        item_keys.update("preview_item." + k for k in body.get("preview_item", {}))
        for key in list(body) + list(body.get("preview_item", {})):
            if any(word in key for word in ("craft", "modified", "recipe", "reagent")):
                crafting_keys[key] += 1

report = [f"# Recipe spike, {time.strftime('%Y-%m-%d %H:%M', time.gmtime())} UTC", ""]
say = report.append
tiers = []
with open(f"{out}/recipes.jsonl", "w", encoding="utf-8") as keep:
    for profession in (get("/data/wow/profession/index") or {}).get("professions", []):
        detail = get(f"/data/wow/profession/{profession['id']}") or {}
        for tier in detail.get("skill_tiers", []):
            body = get(f"/data/wow/profession/{profession['id']}/skill-tier/{tier['id']}") or {}
            recipes = []
            for category in body.get("categories", []):
                for entry in category.get("recipes", []):
                    recipe = get(f"/data/wow/recipe/{entry['id']}")
                    if recipe is None:
                        continue
                    recipe["_category"] = category.get("name")
                    recipes.append(recipe)
                    keep.write(json.dumps({"profession": profession["name"], "tier": tier["id"],
                                           "recipe": recipe}) + "\n")
            tiers.append((profession["name"], tier, body, recipes))
            print(profession["name"], tier.get("name"), len(recipes), flush=True)

say("## Recipes by tier\n")
say("Name match counts the recipes with no crafted item, by how many bronze commodities"
    " have the recipe's name.\n")
say("| profession | tier | levels | recipes | crafted_item | faction crafted_item |"
    " quantity value | quantity min/max | reagents | slots | slot quantity |"
    " name match 0 / 1 / 2 / 3+ |")
say("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |")
top_keys, slot_keys = Counter(), Counter()
for profession, tier, body, recipes in tiers:
    count, match = Counter(), Counter()
    for r in recipes:
        top_keys.update(r.keys())
        quantity = r.get("crafted_quantity") or {}
        slots = r.get("modified_crafting_slots") or []
        for slot in slots:
            slot_keys.update(slot.keys())
        count["item"] += "crafted_item" in r
        count["faction"] += "alliance_crafted_item" in r or "horde_crafted_item" in r
        count["value"] += "value" in quantity
        count["range"] += "minimum" in quantity or "maximum" in quantity
        count["reagents"] += bool(r.get("reagents"))
        count["slots"] += bool(slots)
        count["slotq"] += any("quantity" in s or "count" in s for s in slots)
        if not any(k in r for k in ("crafted_item", "alliance_crafted_item")):
            match[min(3, len(items_by_name.get(r.get("name"), [])))] += 1
    levels = f"{body.get('minimum_skill_level')} to {body.get('maximum_skill_level')}"
    say(f"| {profession} | {tier.get('name')} ({tier['id']}) | {levels} | {len(recipes)} |"
        f" {count['item']} | {count['faction']} | {count['value']} | {count['range']} |"
        f" {count['reagents']} | {count['slots']} | {count['slotq']} |"
        f" {match[0]} / {match[1]} / {match[2]} / {match[3]} |")

say(f"\nRecipe keys: {dict(top_keys)}\n\nSlot keys: {dict(slot_keys)}\n")
say(f"Item keys, of {len(bodies)} items: {dict(item_keys)}\n")
say(f"Item keys about crafting: {dict(crafting_keys)}\n")

say("## Samples from each profession's newest tier\n")
newest = {}
for profession, tier, body, recipes in tiers:
    if recipes and tier["id"] > newest.get(profession, ({"id": 0},))[0]["id"]:
        newest[profession] = (tier, recipes)
for profession, (tier, recipes) in newest.items():
    say(f"### {profession}: {tier.get('name')}\n")
    step = max(1, len(recipes) // 3)
    for r in recipes[::step][:3]:
        say(f"- `{compact(r, 1500)}`")
        ids = items_by_name.get(r.get("name"), [])
        say(f"  - bronze items of that name: {ids}")
    say("")

say("## Items sharing a name\n")
shared = [(n, ids) for n, ids in items_by_name.items() if len(ids) > 1]
say(f"{len(shared)} names cover {sum(len(i) for _, i in shared)} items. The newest:\n")
for name, ids in sorted(shared, key=lambda pair: -max(pair[1]))[:3]:
    for item in ids:
        say(f"- `{compact(bodies[item], 1500)}`")

say("\n## Modified crafting\n")
for kind, field in (("category", "categories"), ("reagent-slot-type", "slot_types")):
    index = get(f"/data/wow/modified-crafting/{kind}/index") or {}
    entries = index.get(field) or next((v for v in index.values() if isinstance(v, list)), [])
    say(f"- {kind}: {len(entries)} entries")
    for entry in entries[-3:]:
        say(f"  - `{compact(get(f'/data/wow/modified-crafting/{kind}/' + str(entry['id'])), 800)}`")

say(f"\n## Failed requests\n\n{len(failed)}: {failed[:20]}")
with open(f"{out}/report.md", "w", encoding="utf-8") as file:
    file.write("\n".join(report) + "\n")
