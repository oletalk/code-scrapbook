local function pick_emoji()
  local out = vim.fn.system(
    "cat ~/.local/share/emoji.txt | wofi --dmenu -i -p emoji 2>/dev/null | cut -d' ' -f1 | tr -d '\\n'"
  )
  if out ~= "" then
    vim.api.nvim_put({ out }, "c", false, true)
  end
end

vim.keymap.set("i", "<C-e>", function()
  vim.cmd("stopinsert")
  pick_emoji()
  vim.cmd("startinsert")
end, { desc = "Pick emoji with wofi" })
