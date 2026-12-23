-- Dark Portal Export, trial 2 (dark-portal #9). `/dpexport` copies what the game says of
-- each recipe in the open profession window into DarkPortalExportDB, which the
-- game writes to disk at /reload or logout. It records no character, realm or
-- account name.
--
-- `/dpexport all` needs no profession. It asks for each recipe by number over
-- the range that holds the recent expansions' recipes, and keeps the fields a
-- crafting margin needs under DarkPortalExportDB.all.

local PER_TICK = 25 -- recipes read in one tick, so that the game never freezes
local TICK_SECONDS = 0.05
local running = false

local function say(text)
    print("|cff66ccffDark Portal:|r " .. text)
end

-- A copy of a value holding only what a saved file can: numbers, strings,
-- booleans and tables of them. Every field is kept, named as the game names
-- it, so that the trial shows what there is.
local function plain(value, depth)
    local kind = type(value)
    if kind == "number" or kind == "string" or kind == "boolean" then
        return value
    elseif kind == "table" and depth < 8 then
        local copy = {}
        for key, inner in pairs(value) do
            if type(key) == "number" or type(key) == "string" then
                copy[key] = plain(inner, depth + 1)
            end
        end
        return copy
    end
end

-- Calls a game function that may be missing or may refuse, and returns its
-- first result, or nil with the reason counted in `failures`.
local function ask(failures, name, owner, ...)
    local call = owner and owner[name]
    if not call then
        failures[name .. ": missing"] = (failures[name .. ": missing"] or 0) + 1
        return nil
    end
    local ok, result = pcall(call, ...)
    if not ok then
        local reason = name .. ": " .. tostring(result)
        failures[reason] = (failures[reason] or 0) + 1
        return nil
    end
    return plain(result, 0)
end

local function read(id, failures)
    local ui = C_TradeSkillUI
    return {
        info = ask(failures, "GetRecipeInfo", ui, id),
        schematic = ask(failures, "GetRecipeSchematic", ui, id, false),
        qualityItems = ask(failures, "GetRecipeQualityItemIDs", ui, id),
        tier = ask(failures, "GetProfessionInfoByRecipeID", ui, id),
        operation = ask(failures, "GetCraftingOperationInfo", ui, id, {}, nil, false),
        cooldown = ask(failures, "GetRecipeCooldown", ui, id),
        spell = ask(failures, "GetSpellInfo", C_Spell, id),
    }
end

local function export()
    if running then
        say("still reading; wait for it to finish.")
        return
    end
    local failures = {}
    local base = ask(failures, "GetBaseProfessionInfo", C_TradeSkillUI)
    local ids = ask(failures, "GetAllRecipeIDs", C_TradeSkillUI)
    if not (base and base.professionID and base.professionID > 0 and ids and #ids > 0) then
        say("open a profession window first, then type /dpexport.")
        return
    end

    local version, build = GetBuildInfo()
    local recipes, at = {}, 0
    running = true
    say(("reading %d recipes of %s..."):format(#ids, base.professionName or "?"))
    C_Timer.NewTicker(TICK_SECONDS, function(ticker)
        for _ = 1, PER_TICK do
            at = at + 1
            local id = ids[at]
            if not id then
                ticker:Cancel()
                running = false
                DarkPortalExportDB = DarkPortalExportDB or {}
                DarkPortalExportDB[base.professionID] = {
                    format = 1,
                    game = version .. "." .. build,
                    locale = GetLocale(),
                    readAt = GetServerTime(),
                    profession = base,
                    recipes = recipes,
                    failures = failures,
                }
                local failed = next(failures) and " Some details were refused; the file says which." or ""
                say(("done: %d recipes.%s Type /reload to write the file."):format(#ids, failed))
                return
            end
            recipes[id] = read(id, failures)
        end
    end)
end

-- The numbers to try. Cooking's Midnight recipes have ability numbers 52044 to
-- 58519. Spell numbers are tried only where the ability numbers find too few.
local ABILITIES = { 48000, 75000 }
local SPELLS = { 1180000, 1330000 }
local ABILITIES_PER_TICK, SPELLS_PER_TICK = 100, 500
local ENOUGH = 500

local function brief(id, info, schematic, failures)
    local ui = C_TradeSkillUI
    local tier = ask(failures, "GetProfessionInfoByRecipeID", ui, id) or {}
    local spell = ask(failures, "GetSpellInfo", C_Spell, id) or {}
    local slots = {}
    for at, slot in ipairs(schematic.reagentSlotSchematics or {}) do
        local items = {}
        for n, reagent in ipairs(slot.reagents or {}) do
            items[n] = reagent.itemID or reagent.currencyID or 0
        end
        slots[at] = {
            units = slot.quantityRequired,
            required = slot.required,
            kind = slot.reagentType,
            items = items,
        }
    end
    return {
        name = (info and info.name) or schematic.name,
        ability = info and info.skillLineAbilityID,
        learned = info and info.learned,
        ranked = info and info.supportsQualities,
        ranks = info and info.maxQuality,
        tier = tier.professionID,
        tierName = tier.professionName,
        kind = schematic.recipeType,
        item = schematic.outputItemID,
        min = schematic.quantityMin,
        max = schematic.quantityMax,
        rankItems = ask(failures, "GetRecipeQualityItemIDs", ui, id),
        castTime = spell.castTime,
        slots = slots,
    }
end

-- Calls `each` with every number from first to last, a batch at a time.
local function sweep(first, last, batch, each, finish)
    local at = first
    C_Timer.NewTicker(TICK_SECONDS, function(ticker)
        for _ = 1, batch do
            if at > last then
                ticker:Cancel()
                finish()
                return
            end
            each(at)
            at = at + 1
        end
    end)
end

local function exportAll()
    if running then
        say("still reading; wait for it to finish.")
        return
    end
    running = true
    local ui, failures, recipes = C_TradeSkillUI, {}, {}
    local count, noSchematic, sweptSpells = 0, 0, false

    local function keep(id, info)
        if recipes[id] then
            return
        end
        local schematic = ask(failures, "GetRecipeSchematic", ui, id, false)
        local slots = schematic and schematic.reagentSlotSchematics
        if schematic and (schematic.outputItemID or (slots and #slots > 0)) then
            recipes[id] = brief(id, info, schematic, failures)
            count = count + 1
        elseif info then
            noSchematic = noSchematic + 1
        end
    end

    local function finish()
        running = false
        local version, build = GetBuildInfo()
        DarkPortalExportDB = DarkPortalExportDB or {}
        DarkPortalExportDB.all = {
            format = 2,
            game = version .. "." .. build,
            locale = GetLocale(),
            readAt = GetServerTime(),
            sweptSpells = sweptSpells,
            noSchematic = noSchematic,
            recipes = recipes,
            failures = failures,
        }
        say(("done: %d recipes. Type /reload to write the file."):format(count))
    end

    say("reading every recent recipe; this takes about a minute...")
    sweep(ABILITIES[1], ABILITIES[2], ABILITIES_PER_TICK, function(ability)
        local info = ask(failures, "GetRecipeInfoForSkillLineAbility", ui, ability)
        if info and info.recipeID then
            keep(info.recipeID, info)
        end
    end, function()
        if count >= ENOUGH then
            finish()
            return
        end
        sweptSpells = true
        say(("%d recipes so far; trying another way, a little longer..."):format(count))
        sweep(SPELLS[1], SPELLS[2], SPELLS_PER_TICK, function(id)
            keep(id, nil)
        end, finish)
    end)
end

SLASH_DARKPORTALEXPORT1 = "/dpexport"
SlashCmdList.DARKPORTALEXPORT = function(words)
    if (words or ""):lower():match("^%s*all%s*$") then
        exportAll()
    else
        export()
    end
end
