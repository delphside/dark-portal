# The notebook

Reads a copy of an environment's export on your own computer. It shows one
item's profile and, across all items, the opportunities and the listings below
the vendor price. The export is in
[5.4.2](../docs/5.4.2-storage-schema.md#the-export), and the measures are in
[5.2.3](../docs/5.2.3-consumable-profiles.md) and
[5.2.4](../docs/5.2.4-opportunity-screen.md).

| File | What it holds |
| --- | --- |
| [`dark-portal.ipynb`](dark-portal.ipynb) | the notebook |
| [`requirements.txt`](requirements.txt) | the Python packages it needs |

## Set it up

Python 3.11 or later is needed. In this folder, once:

```sh
python3 -m venv .venv
.venv/bin/pip install -r requirements.txt
```

## Use it

1. Copy the export, with the host's SSH name for `HOST` and the environment's
   [`DP_ENV`](../docs/5.4.1-configuration.md#deployment-settings), such as `e4`,
   for `ENV`. `sudo` is for a data folder that only the environment's user can
   open. To bring a copy up to date, run all three commands again:

   ```sh
   rm -rf ~/dark-portal-export
   mkdir ~/dark-portal-export
   ssh HOST "sudo tar -C /srv/dp/ENV/export --exclude='*.tmp' -cf - ." |
     tar -C ~/dark-portal-export -xf -
   ```

2. In this folder, open the notebook:

   ```sh
   .venv/bin/jupyter lab dark-portal.ipynb
   ```

3. In its first code cell, set `NAME` to part of an item's name, and `EXPORT`
   if the copy is in another folder. Then choose **Run > Run All Cells**.

After a new copy, choose **Kernel > Restart Kernel and Run All Cells**. Before
you commit a change to the notebook, choose **Edit > Clear Outputs of All
Cells**, because this repository holds no collected data.
