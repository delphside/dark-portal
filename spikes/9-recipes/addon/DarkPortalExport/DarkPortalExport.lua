-- Dark Portal Export, trial 1 (dark-portal #9). Copies what the game says of
-- each recipe in the open profession window into DarkPortalExportDB, which the
-- game writes to disk at /reload or logout. It records no character, realm or
-- account name.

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

SLASH_DARKPORTALEXPORT1 = "/dpexport"
SlashCmdList.DARKPORTALEXPORT = export
