# Changelog

You can install any of these versions: `zoi upgrade --tag --force <tag>`

To install Zoi: `curl -fsSL https://zillowe.pages.dev/scripts/zoi/install.sh | bash`, [more installation methods](./INSTALL.md).

## [Prod. Release 1.44.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.44.0) - 2026-12-31

### ♻️ Refactor

- [`c5036c99`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c5036c99a11f1cf39cea101751ca1b4668b0f59e) *(core)* Drop old settings, trust records and lock entries
- [`f7537653`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f75376532d87352ec2fabb67b4ec26f09751c565) *(system)* Drop what only repaired or read older systems
- [`c8710681`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c8710681c26f736a63b2da7193396b17cdbaf184) *(db)* Only bring databases since Zoi 1.40 up to date
- [`d268232d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d268232dc4bd26a322eadf553e2da603c3a8dfba) *(registry)* Look an archive up under its full version only
- [`37ce6641`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37ce6641776c9e66c300319e855e12a3ea5d8e4a) *(install)* Only install archives with a pool
- [`075e187f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/075e187f33c39a15913c798eca7e3cb22bf9ade0) *(state)* Read only the present state, records and logs
- [`b76bb6d2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b76bb6d23f0643e9d1d3de8d12bb5825c40110ee) *(config)* Drop the old places of completions and base files
- [`9f079485`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9f0794850b236b7bfeaf67a3a4a19ff6afffc37e) *(store)* Read only the present layout

### ✨ Features

- [`1d09ef6e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1d09ef6eefcc0e0803f33e157972629764215237) *(offline)* Unpack an unchanged package set once
- [`ca0c026d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ca0c026db92070a14ea74939bdeb293b55ab6963) *(doctor)* Say what works without bubblewrap and how hooks run
- [`a3239b6c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a3239b6cc81872491e858f5bfd3428192e32058f) *(install)* Record how much room a package takes
- [`672ed258`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/672ed258c4e543acd35577adb8b5a7e95964fa6c) *(history)* Keep the history by default
- [`d00484d9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d00484d9d87648b1f3a0bf56444def52ecd2a14c) *(uninstall)* Look for the places of files once for all packages
- [`8b99f965`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8b99f9654ebee9be8b3de02f01bc3c16fff7d2e6) *(cli)* Protect packages with zoi protect and zoi unprotect
- [`3353d486`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3353d4868ba9ed79b6a68cc889103c6ca7f52abc) *(uninstall)* Let a recipe say that a package is protected
- [`3dc7587b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3dc7587bcb52c4893570d8791dd9c770ca765cd0) *(core)* Wait for the disk less often
- [`16c17347`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/16c1734796ebe42a9b7d27761f6d17873693055d) *(uninstall)* Read what is installed once
- [`6e93072b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6e93072b38c64500608673e6598cf98b3fe424d9) *(lua)* Find out the GPU when a recipe asks for it
- [`dc01b07c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dc01b07cf8941fb35c415dec83e18180a43e0b3b) *(install)* Look for fewer files to find conflicts
- [`e5b3f675`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e5b3f6751210c17d9ad1e265798ae9604cd0b3d2) *(core)* Share the file lists of installed packages
- [`819c685d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/819c685d325c9cba99710e805c87d82e8d70cb77) *(doctor)* Name missing files and damaged databases
- [`4c6adaef`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4c6adaeff4dd4aef2e2b7bfcf11b608650ff31ed) *(db)* Make damaged databases again
- [`45af2687`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/45af26877e1c7abea6a71a3424688c7f79f81aca) *(install)* Read each archive once for all checks
- [`cdb260c5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cdb260c52b7e0cfbf4873a49b8136f3eeb3e7d07) *(install)* Install packages that only add files at once
- [`7c22f05f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7c22f05f78943a3b2476804fe35cd8fce84f52da) *(install)* List the store less often
- [`dd991254`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dd991254519c022628da3026475d93d0def5df82) *(install)* Do not make workers wait for the disk
- [`6f3c64aa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6f3c64aa819450c9da3f377a4313c8b66fe611e8) *(hooks)* Read only the changed font directories
- [`189b5a3b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/189b5a3bf0303dc853070783be7190bd5952f241) *(uninstall)* Look for each directory of a package's files once
- [`3c69ba9d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3c69ba9db812c2362c97834dbcdef0ba8a45c9ee) *(resolver)* Evaluate a recipe once to find and install it
- [`c12b8f50`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c12b8f5057265cd225a56f7117fbc19bad23d515) *(install)* Wait less for the disk
- [`d9ff4a0e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d9ff4a0e4d87e37a2521a15046c14cd0c7665e03) *(store)* Keep what an install or uninstall reads of the store
- [`9f8aa464`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9f8aa464abd5dd6d484121f895b8b75f8e5c7a6e) *(system)* Name the programs that still use replaced files
- [`5c31d829`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5c31d829bb95a1d6decf50af05b19a07e6b57c9c) *(install)* Give files their owners in the system they go to
- [`521af9c5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/521af9c545fc6a9223b790c16d425a1d7cd88f8a) *(hooks)* Run hooks without the network and the shared /tmp
- [`90adde81`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/90adde81c8dd056d3f02bdc6d10ddce8da9b4023) *(list)* Record which keys signed an installed package
- [`597d36dd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/597d36ddd9858106aab0b0c2f0337406d03f0958) *(uninstall)* Try each empty directory once
- [`e701e908`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e701e908c4f3e7b5b07a6f67fe1ac04dee5808ea) *(store)* Look at one package without reading all of them
- [`6eb4b8aa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6eb4b8aac67c787f2ca41a9ad6ca52e08cef5f21) *(solver)* Say what the packages of a conflict need
- [`7577f722`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7577f722861c528ba62751972e137e32dff8a387) *(screen)* Show the progress in the tab or task bar
- [`72ec57de`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/72ec57de61fbbe95447b972a6283945f8952d9f9) *(transaction)* Tell the systemd journal what changed
- [`846e08e2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/846e08e285af44340b356d404788ec488a66fc09) *(install)* Save a resolution to make it again elsewhere
- [`90cf85ff`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/90cf85fff03180955c72711a88c052c87f0499e6) *(cli)* Print list, search and show as JSON
- [`7eacb833`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7eacb8334443792c16c8748b6c59eba41c9a180d) *(doctor)* Find dependencies that are missing or do not fit
- [`f3fc3f69`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f3fc3f69b4346af42c32a8d53cfa1343c0553ad7) *(update)* Update only what fixes a security problem
- [`9d0a69e6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9d0a69e6dfc8a27c64d9cb5c2d47fc10985d8a9a) *(install)* Tell recommended packages from needed ones
- [`8dab9d36`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8dab9d36e4a125ece8aa174123eb007c9723858b) *(lock)* Use one lock for the system's packages
- [`0506b2f2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0506b2f227871c5854102a4e37f5f865db5290cc) *(uninstall)* Protect what the system cannot do without
- [`62b3871a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/62b3871a1701cd7a7b8dc77db2bb84fc694d6469) *(history)* Record who changed packages, how and until when
- [`50450278`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/50450278bb30c4ff1e9018691aa782ba5928b447) *(install)* Update installed packages that are in the way
- [`b6845c40`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b6845c408daaf5b8004f0c94f4304e91e176b6b3) *(sync)* Write only what changed to the index
- [`3ddf5caf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3ddf5cafabab4f0bdcd53bc8730700d7f3fd1319) *(solver)* Take what is installed anyway for a choice
- [`692afeaa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/692afeaa924376b48c42e33a84ee7c06e17f9a98) *(resolver)* Read a recipe once for its own version
- [`9d04e9c9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9d04e9c9e58e567c74307035b7503d0e24b6ef50) *(sync)* Keep the evaluations of recipes that load shared modules
- [`b36a39b2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b36a39b252371f2aa5efa94daf10d92abc727ca6) *(cache)* Delete old archives after an update
- [`fb59c2ca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fb59c2ca0b53e85c0bce1c3bec2a06524a35b555) *(install)* Make deltas work from the installed files
- [`4dc56796`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4dc5679624596f2efad5438c5bd9f59a2cd36809) *(package)* Make deltas much smaller, in one format
- [`c8c6820d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c8c6820d0c611ccae2a4d3b21aba91677c3c6e63) *(install)* Replace the installed version when another is asked for
- [`d3d398a4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d3d398a490555896a8e37808f4b02d0515073b09) *(system)* Let snapshots start with a layer in memory
- [`273bd9bf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/273bd9bf3e1e298fdf6e63bd6260abe40be7966c) *(cli)* Show the size of each dependency in the lists
- [`74e3919a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/74e3919ab281f1f7bd93fbbd7c7e4d3fce636101) *(update)* Remove dependencies the new versions no longer need
- [`cccb97b0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cccb97b06754d34e563dae7e1634a0d83bbbd1fe) *(cli)* List packages in readable tables
- [`bbf2efca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bbf2efcaf051e4c14cb4e04a75b0ce9002ed7afd) *(install)* Install any version a registry still has
- [`4233b4e3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4233b4e376953a74811fc430e263cdf1bdf80880) *(install)* Install the last published build while the newest is built
- [`409d677c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/409d677c494872dac3f989cd2bdcdd90bb50b4fa) *(software-center)* Show each application once, from all its sources
- [`541bb33f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/541bb33f229ed33f88b56e39c73480d8e554c757) *(installer-gui)* Draw the window's buttons where the desktop does not

### 🛡️ Dependencies

- [`e7ab0461`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e7ab0461a79c5296b4d9e9b5b12f9c77a6457145) Update
- [`ab36be85`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ab36be85d6c13b936a56130136fd2251ad178eaa) Lock what zoi-hooks uses
- [`15cd119b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/15cd119b08d5063a805a00c0c211c9a317b413a4) Lock zbsdiff 1.7.0
- [`e87d2496`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e87d24965428f4f85b4f2e0a4c57b1324ddd318b) Use zbsdiff 1.7.0

### 🧪 Testing

- [`b88aa190`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b88aa1903bbe65c70b404505059bfeeee71b64bb) Do not test kept directories on Windows
- [`3123979a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3123979a602c6961e0a7e77fd1ad972238967973) *(install)* Move files to a new sub-package of the same package
- [`5bb8383e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5bb8383eef20613620cab8a6eab6364808eee13c) Pass on Windows
- [`68b4ee84`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/68b4ee84cb27707ddfd4271d57648be80b819a6e) Build and pass on Windows and macOS
- [`dbc8a692`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dbc8a6927393f6edf89bc342676f1ef853ad56ed) *(software-center)* Publish the next catalogue in a later clock tick
- [`37ab13dd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37ab13dd164feab88ddcee198e944bfffecfe84e) *(solver)* Check that the order of a request does not matter
- [`f5e7fa50`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f5e7fa50f42131817d8cd5c97627a34b6bbd09f4) *(install)* Import what the tests use on Windows too
- [`4e98a2fb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4e98a2fb51fe8607558c3532becd7b296baeb3c8) *(bench)* Find the archives of the benchmark again
- [`00fc82fb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/00fc82fb51258a3281ad1d2ad867f56c5b5148df) Follow what vt100 0.18 takes and returns
- [`a821860e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a821860e6fa75401cb266da41912c1584c54ed45) *(cache)* Cover deleting old archives
- [`d307be38`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d307be38d2ed11b259fc67bfc5b1aa17314ec6ae) *(delta)* Cover deltas from the installed files
- [`2b38e713`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2b38e71370619950fe23b0041ff2aa91aaf53e00) *(delta)* Cover the new deltas and what takes their place
- [`a42436e8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a42436e8de00e180ae0725248320bf8cd0622c99) Follow what older versions no longer leave
- [`bdc3c647`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bdc3c647c8af57db7f930111841c0bbcb6964163) *(system)* A booted snapshot has its own kernel last
- [`f3a813d9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f3a813d959e790b5adfbb41be46a8e444885f0f3) *(update)* A renamed package that was not named keeps its old name
- [`d6a6cae2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d6a6cae2671b6fef9dc33439fe27c52b1f2b3c33) *(progress)* Wait until the pipe's reader is really gone
- [`b6adaaad`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b6adaaad5a06f277f749e24c09b325b463033d62) *(update)* Expect a renamed package's unneeded half to be removed
- [`6487ce75`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6487ce7546ff0bfaf090ab94adf6c632a3320c38) *(daemon)* Test zoid with pkgcli

### 🩹 Bug Fixes

- [`b0a03fc5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b0a03fc5b7e90b2683f9f7212b70f6f4f2b6b51b) *(package)* Leave changed configuration files alone in restore
- [`51c749d0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/51c749d01cfc6283dffcfef505c9897e39b3ae3f) *(update)* Follow a sub-package that was renamed in its package
- [`76f78a9b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/76f78a9bf2cfa7b7beba1724069cb0315d842af8) *(uninstall)* Keep the places of files unless a recipe has uninstall()
- [`927b5ba6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/927b5ba6d1b05f4e2f5afa9e84bb3086282490a7) *(alternatives)* Leave the commands of a host system alone
- [`8485d445`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8485d44517a935c32b51ccc17c724a3f0fd5faf5) *(db)* Find packages by the commands they are alternatives for
- [`45f7aac5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/45f7aac58dc8741704ad76fee7901406781e1342) *(install)* Set up the alternatives before the hooks run
- [`d884b5c2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d884b5c24c9b94491074c51100fe1feff7b61f0d) *(alternatives)* Take no command from an installed package
- [`d2f2b4a4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d2f2b4a434be98d39225648cc33f8b0e3dd27d42) *(uninstall)* Remove the empty directories packages made
- [`2c7e1668`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2c7e166870462b36d0b8dbe7fbffc3881638d096) *(install)* Say offline that a version does not exist
- [`4dd96f6c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4dd96f6cd2670d458189069a8a9d7e9974c78883) *(install)* Install only the named packages again with --force
- [`d1655304`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d165530405be03a0ef4f2f334dfdbf902bff50f5) *(hooks)* Show an untrusted hook only to somebody who can answer
- [`97e9eade`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/97e9eade23e580d2ce6c232d85552b39683c9121) *(doctor)* Report only libraries that are really missing
- [`4f736137`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4f73613741e0aba87d135714f5e1f2667fd1da89) *(lock)* Forget what was seen when the lock is released
- [`db39ea79`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/db39ea7955828fd6b2971acceaf3bd2555593b37) *(config)* Keep the comments of a configuration that Zoi edits
- [`cfc0130b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cfc0130b190e0cd382e13f894cfac92ed5801a02) *(db)* Record what an offline package set installs
- [`83bad619`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/83bad619cc5e649af48e0f561e6598209b4883d0) *(install)* Say which versions there are when one does not exist
- [`64764390`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/647643905f384ab8689c3bf4598e048ca1d71690) *(resolver)* Refuse package names that lead out of their registry
- [`e434f882`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e434f882092f2012319a6d1e1d62623cab0c2337) Work in a directory that was deleted
- [`dfb97984`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dfb97984176bb0ed0eaa47d7bd9aa1d9adc43d51) Do not let root's umask close the system
- [`8a5f86cd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8a5f86cdad8471cc466ad20956186de248137c8b) *(lua)* Keep the evaluations of recipes that ask for the scope
- [`a9da8bf0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a9da8bf0fdf0ca7a5505afa3990d6a493ad1145f) *(db)* Do not end with a signal on a full disk
- [`2d7c3aeb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2d7c3aeb5dd239de12950433fb0b478f49553ce4) *(cli)* Go on when the output cannot be written
- [`5e200522`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5e2005225a2bb0cc00f219137f2a22f17d838a56) *(sync)* Keep an offline package set while it is used
- [`b71206d8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b71206d835b9dc488e4e25fb46022d6979abdcad) *(db)* Look a package up by its name, not its repository
- [`ed23fbfa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ed23fbfac1b82631e655a94c7259799929894299) *(db)* Take a database with only the package index for a new one
- [`c82c4290`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c82c4290bc823eec2278917b60aaf2a8dcdfef2f) *(daemon)* List the repositories without the old registry setting
- [`aa7c3eb2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aa7c3eb21f74a75dfe92d41c367ecec5d79d4f83) *(download)* Follow what a failed download now returns
- [`fae91e2a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fae91e2af8c2572f13bda192b601fd37d5bf94b8) *(config)* Drop what was left of the registry setting
- [`9b6adcc8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9b6adcc89362d5816848ddeb97bd6c1c795e6135) *(installer)* Let a missing network follow the profile in saved answers
- [`59e8d0dd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/59e8d0dd77d469a20f956d74efa76e0ef7b9853a) *(system)* Start the installed kernel, also when a kept one is newer
- [`d2121212`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d2121212e96d56a6eef01e58545bb884324ce315) *(install)* Keep one record of a package from two registries
- [`5ff6b2b5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5ff6b2b5c4119567c1b0c4c7a1f4621f898aa155) *(system)* Say how to start zoid when it is not running
- [`12c007a1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/12c007a121835a739671be46e25ba290118737d4) *(cli)* Give the commands with two arguments a struct for them too
- [`256467ba`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/256467baa129cbb28d9738b4282cd3579a2e465e) *(daemon)* Start zoid without waiting for the network
- [`2e75c7e8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2e75c7e87a0c3e98e8d10f7973c73830608b8b3c) *(cli)* Build each command's arguments in a function of its own
- [`b9d7720c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b9d7720c2251a23a40a318c10bdd54e455311b0d) *(download)* Verify archives for a fresh system with this machine's keys
- [`73006981`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7300698189c708c612e50028ab540e2c9a22c6b0) *(daemon)* Do not leave clients waiting for what zoid refuses
- [`cd9c7298`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cd9c729857fb643320fa6b23c589f7e2a30c6576) *(media)* Describe Parlex Linux with its tagline
- [`c5631a16`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c5631a165011a41dca29735fa2ae9610d4cb9be3) *(media)* Describe Parlex Linux better, and name the server image

## [Prod. Release 1.43.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.43.0) - 2026-12-29

### ♻️ Refactor

- [`47517790`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/475177908e6154f3a854a7858b25905d7a851ead) *(software-center)* Tell by its origin whose an entry is
- [`8ce51cca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ce51cca12b04f02dab73306ae55195cc06992bb) *(software-center)* Share the rule that finds the same application

### ✨ Features

- [`19666985`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1966698581ae437f3db1c178c2a296276bb4fd28) *(boot)* Keep the previous initramfs until a new one started
- [`afe5a4fd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/afe5a4fd4938e7d959289e3ecbfdff58ac0f5bde) *(boot)* Keep Limine's menu twice
- [`dc4e3044`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dc4e3044d96a40b02559fb0a053a588e5f3e6c4c) *(boot)* Show Limine's hidden menu for a changed kernel on BIOS
- [`4cead0cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4cead0cc132c0f521c29145040aa17c38a8c6071) *(installer)* Offer zram with a swap file and the monthly btrfs check
- [`3722c2b6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3722c2b681c52e91ea829f2d3dc66f139e6d4762) *(software-center)* Open package files
- [`4113cb2a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4113cb2ad2bff4c3e44d7756db4e6affcf897e20) *(package)* Tell what a package file is and who signed it
- [`afc2e8ad`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/afc2e8adf08ec0ac9fa5ea8e73d7806944145425) *(sync)* Read the AppStream catalog from index/appstream
- [`ac0159e8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ac0159e8374c150fb57c415a38dcdc0875e24073) *(software-center)* Choose when snaps are updated, and turn off their services
- [`28366b14`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/28366b14d6709cdd927bd2e920e2a8204479c241) *(software-center)* Restore and delete saved copies of snaps
- [`fde85de5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fde85de5fe182033320526bb966bab8854243437) *(software-center)* Open snap files and links
- [`95033ff3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/95033ff3a4b6e86685aef3450cd0e094edba3ced) *(software-center)* Choose the version of a snap and hold it
- [`48f99c3c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/48f99c3ca4f4f9ff7d087ebe82551d03b076334f) *(software-center)* Choose what a snap may use
- [`4ec40fc6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4ec40fc64c92e9aee563afcc94a2bf04856abd98) *(software-center)* Say what to do when a snap's change fails
- [`bf45a747`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bf45a747f671d0c841d887effc9661eaad4c2ea4) *(software-center)* Update snaps with everything else
- [`44356d21`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/44356d2161188335262a78084f8f0fb9e11a102f) *(software-center)* Install and remove snaps
- [`1c71f074`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1c71f074cebbbc414383482eac6920fcc02e4897) *(software-center)* Have snapd install, update and remove snaps
- [`54827186`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/548271863082a85635dc9184d997766d80e844a5) *(software-center)* Show snaps and search the Snap Store
- [`0c6ecf43`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0c6ecf432a18f84748f88652b054dafa28b4bc50) *(software-center)* Find snapd and ask it about snaps

### 🧪 Testing

- [`af303b5f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af303b5f7dc77183045c6087d63aa8ee6b23c3e6) Undo an installation when there is nothing to update

### 🩹 Bug Fixes

- [`343dd221`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/343dd221a75d3d82725464b9c0ce2ebdcfa08b01) *(boot)* Shorten a Limine update on BIOS, and sync kept modules
- [`a5f821c1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a5f821c1b166ea88249466ca034b494bd2f87c31) *(core)* Write maps in the order of their keys

## [Prod. Release 1.42.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.42.1) - 2026-12-28

### 🩹 Bug Fixes

- [`caef39d2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/caef39d2dc6f39912ce1721f4e12fe065d6345bf) *(config)* Build other roots with the host's jobs and download_jobs

## [Prod. Release 1.42.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.42.0) - 2026-12-28

### ✨ Features

- [`d31d837e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d31d837e56a67ea9779b01a4ff4e2d69c3058c0d) *(cli)* Show progress in one line at the bottom
- [`1357a5aa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1357a5aa4571b328429b1133ae85f902657e44e6) *(software-center)* Tell what a Flatpak is, and why one is refused
- [`5c8f677c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5c8f677c2f0247f70b07b8759c4b0616e7de9ea7) *(software-center)* Copy a Flatpak to a drive
- [`662c1530`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/662c153000bc8dae6f5aac716355b6e47ca6c29a) *(software-center)* Download the updates of Flatpak for later
- [`e2754ec3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e2754ec31c826a6ad273bf14f2d3d7b0d35f3def) *(software-center)* Look after Flatpak in Maintenance
- [`4d24ef08`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4d24ef082f565f430f3a158d0e55ac86eeee2203) *(software-center)* Set up a source of Flatpak on its page
- [`7d113f6c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7d113f6cf81d26a5f576ee2071b0310fad19ecd0) *(software-center)* Move a Flatpak between the user and everyone
- [`00a5c3ec`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/00a5c3ec0c59a5d90028f3f73c67aa024a8eb31c) *(software-center)* Keep and bring back the data of a Flatpak
- [`7688b870`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7688b870b904b4c21be535878dcc7e07a7f5404c) *(installer)* Choose what the system shows while it starts
- [`c78456ed`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c78456ed2faf89b048dd8d86cd98ad6ffdc72296) *(system)* Rebuild the initramfs when Bootvine changes
- [`a16ba209`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a16ba209c21b7b5d64c3e38e93e9171d664d60d3) *(software-center)* Choose the version of a Flatpak
- [`c04e024a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c04e024a80c3c2ae1e5ec5b1ad3463c6cade4d5d) *(package)* Record libraries without a soname and .pc links
- [`f8dd435b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f8dd435b9d297df18aa7e8281b4b9eb9ea068e75) *(software-center)* Take back files that Flatpaks were given
- [`bcdec5f6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bcdec5f60311fe12dd3071cae1e69ce7fa24863d) *(software-center)* Change what Flatpaks may do
- [`1c1ae40a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1c1ae40a40176d46ef028f874df29b1b9b8e9187) *(software-center)* Install .flatpak files
- [`1476d16d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1476d16d3e6ba5dc3c71a91801561cea8e848a3a) *(software-center)* Ship the helper for Flatpak
- [`2e803172`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2e803172ef8c018a3c0e3e1fc5723370b0e27a74) *(software-center)* Work with Flatpak through its library

### 🧪 Testing

- [`9f032b02`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9f032b022c8a891122e759b1fda05250649a9545) *(system)* Compare the paths of a system on Windows too

### 🩹 Bug Fixes

- [`11cdcf6c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/11cdcf6ce6488bc4e955aebf8a7b3887f75dd825) *(cli)* Keep the live line while a package is installed through sudo
- [`7dc5d371`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7dc5d3718171571801299ef51d57d00ddb62c088) *(install)* Run the hooks of verified packages without a question
- [`664577b6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/664577b686a0becd1767e4e9ffe9458126240a1b) *(system)* Label the snapshot records although their directory is listed
- [`46abef87`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/46abef877921a3f66458f80d13e53b1b730cf4ea) *(install)* Tell what is really downloaded
- [`0e988066`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0e98806687601048e370eedca31c9bc4a701d347) *(install)* Plan downloads without asking for every archive
- [`2f78440e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2f78440edf96725bd5b9ae717dcfe77aac148a7e) *(install)* Look for conflicts without downloading file lists
- [`ddfed1b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ddfed1b72d93ec5b1b3dba8fe0ab64f07c7d375d) *(software-center)* Have the signatures of new Flatpak sources checked
- [`09358aef`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/09358aef545cd68251ceb292e453207df68925f2) *(software-center)* Show that the list in a question scrolls
- [`4b409718`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4b409718ec5b5f548e3ba18a40cca3141263a181) *(security)* Label what is mounted below the root for SELinux
- [`24ef68e0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/24ef68e00341a5140a6e84c2eb7feb732a07196c) *(software-center)* Write the newest version of a Flatpak in one sentence
- [`c0772691`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c077269190452276ac70388ad6583e8edc203c8d) *(software-center)* Check the notes of holds that are read
- [`966d6270`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/966d62705478963e1c659e3504f86e654c9db959) *(hooks)* Report no failure when there are no local icon themes
- [`221c0e7d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/221c0e7d64e947173ba4bfe3d40561dc4e542eda) *(install)* Warn about missing libraries only when it is true
- [`d41570fd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d41570fd7a7b610f4c1f0c4afd375b2abd6ac944) *(software-center)* Keep Flatpak to Linux
- [`4a2d1d0f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4a2d1d0f84b474bf509431bd1e6f5d2c2e783d62) *(installer)* Refuse an incomplete configuration before the countdown
- [`d0895996`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d089599693b56c3bfdac396079629003626f6291) *(software-center)* Say how the Flatpak helper ended
- [`0d7e2dfd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d7e2dfd36d1e7a545f3057f53084e973091a4ab) *(software-center)* Tell a Flatpak that fails from a missing one

## [Prod. Release 1.41.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.41.0) - 2026-12-27

### ♻️ Refactor

- [`9bb17e04`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9bb17e04a5e8d640db56f96611aaf8496555274f) *(software-center)* Run commands in a module of their own

### ✨ Features

- [`03367c3e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/03367c3eea8b189c5a2861a7160597ec95f4e078) *(software-center)* Keep changed files, and go back to a setup
- [`07d99110`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/07d991100876fb4ed2ffec2bc897dac1c9f4ad24) *(home)* Replace single files, and give a rollback's plan as JSON
- [`e755f193`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e755f19396c2e824b7f24b4d3dd8cdc204255b8f) *(software-center)* Show what applying My setup does
- [`1d405c32`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1d405c32ebe817b007067272bfa0aa9daafb8290) *(home)* Install listed Flatpak applications for the user
- [`2abcc4ff`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2abcc4ffbbc36063f8711883463f43c3a87dc712) *(home)* Declare settings of GNOME and KDE
- [`f5d1b25d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f5d1b25d4bf5dd816c6b9c1cac4405864aa5d604) *(home)* Declare background services of the user
- [`6a063ab9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6a063ab97a94a8886d29267df079e2374cd5c812) *(home)* Keep the last applies, and go back to one
- [`f8375dc2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f8375dc2e06e879a08725a9c51b7537004b4f92e) *(home)* Write files with text, values and secrets
- [`27fcea68`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/27fcea68eac9be654b02078bfbbf9ca11a7fc620) *(home)* Load the variables in every shell
- [`0b6d2a32`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0b6d2a32b21fa839b97c96a33e0943215a9d82e1) *(home)* Show what an apply would change
- [`9ae8638e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ae8638e013168c600f468517be41aa37b28a218) *(home)* Remove what home.lua no longer has
- [`9ef22764`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ef227643f8b4171fbc0df4447a52ae5166f152b) *(system)* Update the devices' firmware with zoi system firmware
- [`6daae46d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6daae46d640427f17e6336e8a752fc3a53a73824) *(sync)* Fetch only the newest files of a registry
- [`67760a27`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67760a27640802673c1f4240454f7729aa16e9db) *(gui)* Give all graphical programs the same themes
- [`f42b1165`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f42b1165559efb9cb5ce923a857c9ef0d6ce0fec) *(installer)* Take the distribution from its package only
- [`776b754a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/776b754a5594f9a4d36f6599661af72902f383e7) *(system)* Treat Parlex Linux as any ZoiOS distribution
- [`589fc2ff`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/589fc2ff3e2fccba6ebaabd926fe0322a167b31c) *(installer)* Install Tailscale on servers, turned off
- [`5a338f7b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5a338f7b2205ed33b26b2243e0db82a7723cf900) *(installer)* Give servers firmware updates with fwupd
- [`07c03057`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/07c0305797e77ecc318382e4dc396f7e1ee35fe0) *(installer)* Add administration tools to the server profile
- [`fe2ee961`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fe2ee9612a43a04205cd3ebd426fc3acde685b96) *(installer)* Give Parlex Linux exactly four profiles
- [`37c6ecd0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37c6ecd09139b678d6e6f660a87cca0a00a9f773) *(software-center)* Install add-ons for Flatpaks
- [`ac26e249`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ac26e249d6aecdcd45121bd724101ada82a00db5) *(software-center)* Open files and links for Flatpak
- [`2b06a87b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2b06a87b64095052a919d5c2b33bc1a13783ae4d) *(software-center)* Clean up after Flatpak
- [`2a94d2d1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2a94d2d1e811fd3b62e3baeaab6d3995d5ad472e) *(software-center)* Add and turn off Flatpak's sources
- [`d16e2405`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d16e24055d9a33ca0d39e3904fc2f1879fe867af) *(software-center)* Update Flatpaks and tell of their updates
- [`a4fd73c6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a4fd73c6e9b355c96ff55b35e8c9c71df357527e) *(software-center)* Install and remove Flatpaks
- [`f176bdb4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f176bdb442cded1c0d41d247f43521816d820e6a) *(software-center)* Show what Flatpak has next to what Zoi has
- [`1c3c63a9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1c3c63a90866759451032b1f670b2599e269bf7e) *(software-center)* Read what the remotes of Flatpak offer
- [`9178c269`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9178c2694efb1facd3b3d598ae6df57684571f89) *(software-center)* Find Flatpak and read what it has

### 🛡️ Dependencies

- [`c4de5da2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c4de5da2a6dec2e74867dbd16bf3be7ab1bf6ac5) Add what zoi-system uses to the lock file
- [`ccbe0816`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ccbe08165728695937137d5b499cc37380b33d01) Update
- [`8032d010`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8032d0103da597f4760fe6814cfd003b164df15a) Update zbus to 6.9.0

### 🧪 Testing

- [`1f1685e0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1f1685e08ebcb05b8d7483dd6586719b93f55f70) *(home)* Expect the directories of the system it runs on
- [`f3aab93a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f3aab93a1cc0865857a0fdf177493aa0baeec893) *(software-center)* Let the Flatpak tests hold on every processor
- [`2fa01116`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2fa011165c4a276957e2ae53b227088e64a9cb47) *(software-center)* Try a real Flatpak in CI
- [`395cfa1e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/395cfa1e492846a1917b75c33846eebf6c445c9a) *(software-center)* Have the made-up Flatpak fail when it is meant to

### 🩹 Bug Fixes

- [`cbd72315`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cbd723153250f7d5a4d03473baa3e91f0f6b4fc5) *(windows)* Give zoi as much stack as on Linux
- [`eca20a18`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eca20a18152a7893a33c4318fab4ebec0b879eab) *(home)* Load the variables on macOS beside the old line
- [`0fe880a0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0fe880a0e0f85c0b5952411b37a5361fda9d0905) *(home)* Keep one variable from hiding the others in zsh
- [`8fafe9bf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8fafe9bf1aba80b2f7ed988b2847b22dc418b944) *(home)* Import only what Windows uses
- [`930cb11d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/930cb11d903a9d315d06bb585b1b43088d96e470) *(software-center)* Open files and links in the window that is open
- [`31372e52`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/31372e526a1e78f74cf36a2a3f708b6e178ff8e5) *(software-center)* Let Flatpak ask for the password
- [`ac445cb9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ac445cb9168f1bbb959279d9143efa2fce268e7e) *(software-center)* Say why Discover is empty
- [`81663445`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/81663445b12fa281448fc3447ccd77cad143c6a9) *(software-center)* Show the installed version of a Flatpak
- [`04684c5a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/04684c5a1f35aca7916d17e415f15735d92d7c60) *(package)* Let the packages of a pure build bring /etc/os-release
- [`442eb24e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/442eb24e2399b0672f40421eff9e7e62d8f2f0ec) *(home)* Let one part that fails stop nothing else
- [`dad9face`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dad9face9f8573a5dd20893812e79c7b7b554760) *(git)* Never work on the repository a git hook runs for
- [`82686fbe`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/82686fbe04e687f06b38ad8db3ca0eefafb217ed) *(install)* Update what an install needs in one transaction
- [`8c27e315`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8c27e315dc15a246c0ad24be811ae34dcef42369) *(package)* Do not count lost inline functions as ABI breaks
- [`6ce017da`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6ce017da82e9a6c7c70b2f630dbdb04e5852f9a1) *(download)* Do not take silence for a published archive in --check
- [`19cb59ac`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/19cb59ac71775358ed5cc0611a945d5653371f2a) *(installer)* Check every package before the disks are erased
- [`4917a3ea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4917a3ea143f74299624a3bbdbfa5e089889a81d) *(lua)* Install the file that a completion link leads to
- [`10092c50`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/10092c50acd315cf47323631e375d7a6af80d7a2) *(lua)* Install the file that a license link leads to
- [`80d56bbd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/80d56bbd734cdd1551916e6f650eba2d79f77c8a) *(lint)* Say which license is a link that leads nowhere
- [`9e9fd7a6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9e9fd7a6bb330a720144e1a6fe765f9c54accfae) *(software-center)* Let no other Flatpak source pass for Flathub
- [`aec62699`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aec6269943477158d0aa2ccd61185a2b62c7d6c9) *(software-center)* Read Flatpak's rows without their empty cells
- [`44e339e8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/44e339e8c7f201c85679cf13717a7b7af8fe3512) *(software-center)* Ask Flatpak sources that were just added
- [`88839a6c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/88839a6cea38b38ebf20ee9a621a67ae59d835a9) *(software-center)* Claim a sandbox only where it holds
- [`b0249ed8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b0249ed832402eb6394e4a5273da6028dc0f21ca) *(software-center)* Do not wait for a Flatpak that does not answer

## [Prod. Release 1.40.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.40.1) - 2026-12-27

### 🧪 Testing

- [`668034f1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/668034f10f11e9fc47afab6e067b2eb6e902f118) Notice when a test in its own process does not run
- [`06f618e0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/06f618e00756d69ada4ce00cd1027ad7cfeb09c3) Correct two tests of split and renamed packages

### 🩹 Bug Fixes

- [`216d3561`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/216d35615f55d45f67edb27832ac9dcad10f236e) *(resolver)* Find packages an earlier Zoi lost in a rollback
- [`61b788a9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/61b788a9b61338019eb9038230b218f3362c3970) *(helper)* Only change split and renamed system packages as root
- [`2496f107`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2496f107caa334414743dd5c029ecf19725f1900) *(uninstall)* Remove packages that are not completely split
- [`20b599ea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/20b599ea1c54b08d875797b946884c041e5f7dbd) *(update)* Finish split system packages for a user without root
- [`a66e063c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a66e063cbe4e6f05f5d5846c4eb4618075b0b5da) *(uninstall)* Do not take a leftover latest link for a version
- [`e0669744`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e06697441a9fae037baff60989866d634e307bee) *(rollback)* Clear sub-packages away when an undo is resumed
- [`1873357d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1873357df4fa63399fd4ff5e429b2f17a3b437a8) *(install)* Say to update a whole package before a part of it
- [`fa46dab5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fa46dab526f24fd3871dca51a9ea121f39a11153) *(update)* Rename system packages for a user without root
- [`d0e87192`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d0e871927525ae4156037a426ed73fd24f550455) *(install)* Install packages from git repositories again
- [`e0d3453c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e0d3453cc64b390a9d5a4e0229e645da9d59407e) *(update)* Wait for every main sub-package of a split package
- [`5de85c21`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5de85c218a2007e15eca3708f110ee91c64c0760) *(update)* Rename a split package that had taken in another one
- [`3b5c7688`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3b5c76881c3911052eaacfc0f7903857f776975f) *(core)* Replace a package's latest link in one step
- [`276362b6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/276362b677a65c3708ae38c31a881e9f19fa3a59) *(install)* Refuse an archive of another package
- [`5972acd6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5972acd6f6716fa7a0f8853b3305158b20c1bcaf) *(update)* Keep pins, reasons and system.lua entries of renamed packages
- [`dc033cca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dc033cca5738f9f066bbf204e15b79d21e70ee2f) *(install)* Install the build dependencies of registry packages
- [`17779fa9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/17779fa91e31895f602f5dde83451833ce24fbe1) *(install)* Reinstall a build on overlayfs
- [`ed860bee`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ed860bee5d5b52218e9eaca32b42f2c6d3a7ed79) *(update)* Update packages that were split since they were installed

## [Prod. Release 1.40.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.40.0) - 2026-12-26

### 🔀 Merge Requests

- Docs: Describe Zoi 1.40 [!195](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/195) by @zillowez
- CI: Test every released platform and only build what changed [!174](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/174) by @zillowez

### ♻️ Refactor

- [`c397e479`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c397e4799d28c77c233b69f729931beb78a2a761) *(installer)* Follow Zoidberg's nested package names
- [`06f64bd2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/06f64bd2f76daca0a03b478c1336d29f50481e58) *(installer-gui)* Build the interface from Napled's components

### ✨ Features

- [`197a8d94`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/197a8d94be410ea327275e97f746a5413003d79c) *(installer)* Ship the pictures of Plasma and GNOME
- [`7c3fc945`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7c3fc945399a55e4fccb709803ea00c7d3bf9ada) *(media-writer)* Write drives on macOS and Windows
- [`63c72cb6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/63c72cb6aa52dc1b8c5f190f809f9a3b5514eee4) *(media-writer)* Add screenshots to the MetaInfo
- [`65288e37`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/65288e37d9c481c4b2f1a8395da443786bfe1267) *(media-writer)* Add the window of the ZoiOS Media Writer
- [`eec87148`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eec87148c311b6770604b006572dad3162411a7a) *(software-center)* Add screenshots to the MetaInfo of both apps
- [`96e54acb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/96e54acbf4efa29ac6f54cdbd8507b2bf7f57e86) *(transaction)* Warn of security problems that undoing brings back
- [`025b24f1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/025b24f13bb96521c78de16ab2b489a8c8e351fd) *(media)* Add the engine of the ZoiOS Media Writer
- [`0dd78b19`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0dd78b195e10ce51be60c2bcb16e3e9b40d715fb) *(core)* Tell wrong signatures from unknown ones, and stop downloads
- [`538817c1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/538817c1358316e552d8229019fcd5417399f065) *(software-center)* Search for commands and files, and read manuals
- [`5b06ba35`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5b06ba3542f89ed37cf32dfdf35b1f5336642f03) *(software-center)* Apply and move a setup, reports, the terminal, About
- [`8b1ffd5a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8b1ffd5ad3550402feea3058c9b6dc8227d74c16) *(software-center)* Details of changes, and several packages at once
- [`4ab6e198`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4ab6e198d4d9f8dff93477555329e4740667e515) *(software-center)* Choose repositories, keys and extensions
- [`c54431dd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c54431dd121e8692cf9ceca7235f10bda774d016) *(extension)* List extensions, look at one first, and trust plugins
- [`1fc0cd52`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1fc0cd52df65db549d49987665f9edf20e888bff) *(software-center)* Choose updates, and say what is held back
- [`67ac2713`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67ac271385e755c2099e2ed4806dbd42e7aaa2ee) *(upgrade)* Look for a newer Zoi with --check
- [`f57a2f11`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f57a2f11f6f6d4e08928bd7844e33e308ba7136d) *(update)* Say why an update is held back
- [`5b7fd52c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5b7fd52c134e65cad23a34b4080d6c696f00fc13) *(software-center)* Show what an install or removal comes to
- [`129955ab`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/129955abeba8bb03f6aad6083143238a2ca0049c) *(install)* Tell of choices and extras in the plan
- [`a6b144f4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a6b144f4776e4785401de2db29cb82d49e7c4725) *(software-center)* Go back a version with two copies too
- [`814ae24d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/814ae24dc5b95107703df2c527d8f62e18e2f51b) *(installer)* Offer virtual machines and a daily virus scan
- [`0d5252f4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d5252f4e14f4288096760a504fc4165e7f8ad8a) *(installer)* Show known security problems in the review
- [`69fb66bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/69fb66bb9b02fb61d6ebb1d0245965572c13ffaa) *(audit)* Audit what a fresh system would get
- [`46900e19`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/46900e19d3dbae23303b469accd9bfeca98d9d40) *(software-center)* Ask about security problems by ID
- [`bf64a147`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bf64a147f9414de91520479a53ffa43a8ec3ee95) *(system)* Pass the run's options on to zoid
- [`a7e0d64f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a7e0d64fdf56bd178b004f1c994ce961c2dccedf) *(security)* Ask about known problems despite --yes
- [`2d13e9e3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2d13e9e3e2d0eb6b6eeb57b368aca4ee942842a7) *(cli)* Print doctor, autoremove and cache plans as JSON
- [`11ee1f63`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/11ee1f631ee6f842261f76b5dfe0976aaf636768) *(cli)* Pick an installed copy with --scope
- [`2ad81bde`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2ad81bde9cd6153586fcd7ab0e4c5db2f2e04863) *(software-center)* Use Napled's links, lists, filters and cards
- [`a1f1aacd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a1f1aacd6b2ede3f9c776360f5b35993ff44461d) *(installer-gui)* Use Napled's radio cards and icon wells
- [`9fed3dbb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9fed3dbb6e93bd1683d30da17302f27046bc3a5b) *(software-center)* Look after snapshots, states and startup
- [`56d2809b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/56d2809b3289188d9f593db56e9bf3af66a993cc) *(software-center)* Look after space, services and default commands
- [`77b50682`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/77b506828851c088c44d1f83d66a93baa02a2e9b) *(software-center)* Say more about what is installed
- [`ca5b1aec`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ca5b1aec1adc89571dbc7940dc7cf25cbfd253d9) *(software-center)* Give Maintenance and Sources tabs
- [`52ebcfc9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/52ebcfc93ffebd474893edaf5baacec2fe3a96c5) *(software-center)* Say what helps when something fails
- [`7daa0d55`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7daa0d559d419b773bba37b7ba8b0146a717be30) *(software-center)* Notify about updates, and answer what packages ask
- [`144c6301`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/144c6301b07ab7c25697df6519f15119ca091cf2) *(installer-gui)* Partition disks by hand, with a keyboard and a screen reader
- [`161b2f9d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/161b2f9dcb7c0bcaa93cc6f5e8b580f5b50e2f43) *(daemon)* Install prepared updates at startup, and report them to desktops
- [`39fe4000`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/39fe40002f240ce53ed95a71b1d32728e6782d4c) *(system)* Preview what system.lua changes, and apply it without lockouts
- [`654b52d2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/654b52d26baf00c38c2d557fb1c09197dee973de) *(snapshot)* Roll back safely, and compare and restore single files
- [`7514dff4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7514dff4617034398af611a4ce7187048d62dddc) *(transaction)* Undo interrupted changes, and keep what cannot be undone
- [`57c1709c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/57c1709c76abe11b2e2c9e294c8926b01dca6525) *(install)* Survive interruptions, and check conflicts, space and ownership first
- [`7336e084`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7336e0849ed524d73239916161b661bd4fa199af) *(package)* Build in isolation, reproducibly and without the network
- [`e1ac6f24`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e1ac6f24b549dff80ca7509a77137c0f67ea17e3) *(sandbox)* Limit system calls and desktop access of sandboxed programs
- [`bc2a8baa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bc2a8baa974d67e2e08644399cee34c10efd159e) *(service)* Manage services on systemd, OpenRC, launchd and Windows
- [`2f1efba3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2f1efba384803bcc398cbc242fd6bba8313819f4) *(distro-check)* Check images and containers, and report without false failures
- [`6ad9afc6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6ad9afc672899fa08c2c53bac64d1975269abc20) *(core)* Match patterns with globset and quote with shlex
- [`a0b3cefc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a0b3cefc4053c3a92e85eeb71aae1e185f135c0c) *(system)* Support SELinux, and make it Parlex Linux's default
- [`b170a40a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b170a40aac75d1e7c1ba53318cd09b3c0ace8d74) *(installer)* Offer a sandbox, outgoing blocking, notifications and checks
- [`1a09e63d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1a09e63ddd13718d792e24fc7da20f29ba861f14) *(installer)* Offer privacy and security options, and the hardened kernel
- [`3d94cc8f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3d94cc8fb8a07a991602690521f9c5c729566bef) *(system)* Apply kernel live patches
- [`7186a934`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7186a934a82e5a4fe4db46e74d9e5fc07c7408ae) *(package)* Give pure builds secrets with --secret
- [`e057a3f8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e057a3f8ce38c1964ad2b3db5296fbfc5e2df530) *(package)* Strip LTO data from static libraries
- [`286771fb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/286771fbf0f35ad7afac0e093a2968f981002ebb) *(installer-gui)* Add a light theme
- [`14ecd37c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/14ecd37cfa33f4464f1c3d23c8a7aedaf80db389) *(installer)* Start with a simple installation
- [`31e64f13`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/31e64f13341a097f5a0e94d14134f4171dc56da0) *(installer)* Add root SSH keys, /var and /srv, zram, ufw and saving to USB
- [`a2386216`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a2386216b38b8e8507b0b00acbe639a8c4060fbc) *(installer)* Offer Stratis
- [`f58ff54c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f58ff54cfc82b377fe18fd3c57b70655160735d4) *(installer)* Offer ZFS, and suggest btrfs first
- [`2a7b64b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2a7b64b74d30ebf0249b2bc28e2fad93280b7f1e) *(installer)* Shrink a partition to make room beside other systems
- [`f7a01a42`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f7a01a4251faa8e586687495e36b0302cb3b9961) *(installer)* Load drivers and installer updates from a USB stick
- [`3bee206d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3bee206d1e055858045271abf005bbf7ebfaf4db) *(installer)* Add OPAL drives, a backup passphrase and key escrow
- [`8ec760a8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ec760a8f992ac20681f987f644cc614754b8b57) *(installer)* Install to iSCSI and NVMe over TCP disks
- [`e96809a9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e96809a9845e7737d1173706d82cddec07b6631f) *(installer)* Add RAID4, RAID5, RAID6 and thin LVM volumes
- [`9084c865`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9084c86578b56545281e18a0f4a55c3dedc80a83) *(installer)* Add application groups, network links, first user and domains
- [`fc84afb7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fc84afb75dfc14134994bdb3c888e42a45370b60) *(installer)* Set up hibernation
- [`4d338211`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4d3382111d3f68ca9e2159e686f3d8e33ba943e3) *(installer)* Guess answers, log users in and act on failures
- [`a90ffea3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a90ffea3f3de266c5d5a93b68d870cf0ff305a5d) *(boot)* Support Limine fully and make it the desktops' default
- [`387fd7ab`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/387fd7abb8aa37d59cb9731c29004e5365359232) *(installer)* Check the requirements, save the log and take SSH keys
- [`9ae58987`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ae589876c97d86d0d5b2d8c1437c5dc96048a93) *(installer)* Offer a recovery key for encrypted disks
- [`67dc1deb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67dc1deb153225f20ef3f6d134bc247aa94e4587) *(sync)* Tell about waiting updates at login
- [`3eb2d249`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3eb2d249052da862fcac6001bfc82ef9c9510cc6) *(installer)* Ask for the DNS servers and install a firewall everywhere
- [`b8c09237`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b8c09237bf803903c0b23fb5da40a5a88bff8435) *(system)* Choose the DNS servers in system.lua
- [`35e64edf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/35e64edf4d2413010555a5cc8e4c5cc4b6c5537c) Add the Night theme to the Software Center and installer
- [`d4cde981`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d4cde981ef539f1b00389a460ae420afcf243165) *(software-center)* Release it for Linux, macOS and Windows
- [`772867f3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/772867f38d7dc8843c929c0a8b1b8f1dfe04d5c7) *(software-center)* Open applications on macOS and Windows
- [`2d48a460`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2d48a460bda2fb39bc8df95bc92f9ce469eabdee) *(software-center)* Add a graphical software center
- [`6b75b27f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6b75b27f929e13f7797d64286767a3303eabbe9a) *(cli)* Change config.yaml, system.lua and home.lua with commands
- [`88d4c792`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/88d4c792cc03d00134a6a6a4cbb645c2e8922ff2) *(lua)* Add title, long_description, icon, screenshots and categories to recipes
- [`b2809aa5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b2809aa5a9e601461b1b5b00811bf94dedb0793c) *(installer)* Install again over a system and keep /home
- [`4a67c165`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4a67c165c9b966520ecaec4274d16ff33ab58eb3) *(installer)* Ask for full names and SSH keys, and run pre_commands
- [`f5902300`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f59023007f1dc670ea74a55aa887d0aee75467c8) *(system)* Add full_name and ssh_keys to users in system.lua
- [`0019b824`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0019b824b9661b4cef74126b051446a58af03aff) *(installer-gui)* Show screenshots of the profiles
- [`6c2396fd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6c2396fd16ad6a565a680276ac3ce532e3bc36b8) *(system)* Say when an update brings a new version of the distribution
- [`83d00c85`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/83d00c85f0433d0bb41395e2fcdc4145fb911151) *(installer)* Install NVIDIA's driver, scrub btrfs, keep zswap off zram, and enable the desktops' timers
- [`c2b1e14c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c2b1e14c0a10c673ac731c86a8662fb0cf5ab5ec) *(uninstall)* Remove the dependencies nothing needs any more by default

### 🛡️ Dependencies

- [`f3fc4273`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f3fc4273fb24c4b495242a9611c3f084900c2e19) *(media-writer)* Read the Windows registry with winreg
- [`67eb4bc6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67eb4bc6adc74524d4dd95a264502b495a672de2) Update napled to 0.4.0
- [`d4fe96ac`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d4fe96ace5221541e262a0fb6cbc0be07b5256e7) Replace fs2, xz2 and winapi with maintained crates
- [`4ff32479`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4ff32479a134ca71a9cb4c281de6004cd0f848ac) Update
- [`aede2e50`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aede2e50a72d996c34ce228658e08fb6a0e1cfa4) Update napled to 0.3.0

### 🧪 Testing

- [`006044ee`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/006044eea24d87d59975168ff5a2a6e01b5541f9) *(media-writer)* Attach the disks on Windows without diskpart
- [`715367d7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/715367d7b6cd9199e75b708bdc51bcdac0ef6cf0) Close the databases of a test after it
- [`cf2e66de`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cf2e66dee706287583191191efe3eaaa7719b692) *(media)* Do not depend on the speed of the machine
- [`34c80cd8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/34c80cd8b3891581095eb5921d1839cef2aeeb0a) Do not depend on the keys built into a release
- [`2e1cdb0f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2e1cdb0f62d0491a5baa9da4dd95392f1aebc172) *(telemetry)* Wait for the server before counting its requests
- [`1c380838`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1c38083896c21508ed83ebdd65f0d6ef663f33ac) *(package)* Cover package identity checks and embedded signature states
- [`df71b2bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/df71b2bb80729043ebd9912b9a60bfbc93aaf185) *(sync)* Make the first copy with git, which libgit2 cannot
- [`24adff63`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/24adff630613066f72826f43cfe0e38f61ee617e) *(sync)* Give git its small commit dates in a form it accepts
- [`506852de`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/506852defcefb119684ed42c623a4e60d50ee9ff) *(installer)* Expect the review's wider action column

### 🩹 Bug Fixes

- [`a46cead5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a46cead5e93ed6e4ecb43e61771f3b6bc0fc8783) *(daemon)* Read output that is not UTF-8 to its end
- [`ccf0972e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ccf0972e11ad1088712b2354a945bd912a04c1aa) *(update)* Do not fail after a named package was replaced
- [`bb57de2d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bb57de2dfe75e5696e0ba33a9b5cbaf98631b74d) *(package)* Limit what a signature over the uncompressed tar reads
- [`8ce825cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ce825cc24a8896f35e27335b17dbf79650a717f) *(software-center)* Name security problems that undoing brings back
- [`b26de838`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b26de838c40ed9b55948f82eb3196480417cc0e5) *(hooks)* Run global hooks for build dependencies
- [`54edbbd4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/54edbbd4a9ee7c16fa5c0b1eeb24275de20124b3) *(cli)* Write scopes, reasons and hook failures for people
- [`e511034b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e511034b2fc77bd077c85c9fea7956fcd3d418f1) *(package)* Say how a sandboxed build ended
- [`2d196aa0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2d196aa0fdadeb546da2ccac820a888859b23045) *(pgp)* Say why a signature is refused
- [`2b4ebee6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2b4ebee6bd71cec56c00ada5a80003ec1597e50f) *(installer)* Leave Secure Boot off unless it is chosen
- [`26ea6b66`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/26ea6b6666c5a755f0a0896cc30487d6e880ef7d) *(security)* Follow the kernel's own lockdown under Secure Boot
- [`111ede3e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/111ede3e2330f6e0f5719e96c7f56ad893e2a9d8) *(media-writer)* Say which LVM, RAID or encryption holds a drive
- [`2345e084`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2345e0845bd2cb9ddafffbaba668ad48daa52e59) *(media-writer)* Leave the page alone when Esc closes a question
- [`6d5bd7ca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6d5bd7cae58ecbc4d16305e0d4805887bc85fa95) *(media-writer)* Stop at once while the system asks for the password
- [`c69e1b83`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c69e1b83d7a1208dbbf78a029bbafe619f7a577b) *(media-writer)* Drop the hint to plug a drive in again once it is
- [`291f7570`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/291f757009371a58bca87db6651e54fdd076d659) *(media-writer)* Say when the desktop cannot open its file window
- [`502c20f2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/502c20f25768c0f54c41a54e1bf10c4aaa7f33af) *(media-writer)* Offer drives where the page file has a letter
- [`3a578df2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3a578df2957ed3fb2d1ebe69a5599c90b5b63189) *(service)* Keep services as the user left them on a replacement
- [`862753d5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/862753d5d099e9973271bdc096548fa9d8563ef1) *(update)* Keep changed configuration when a package is replaced
- [`7586b3a0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7586b3a0540990d91c3665db48e0daeaed6b8edf) *(sync)* Leave archives out of an index made offline
- [`3418f864`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3418f864983c971986015033f2b7897b00db277b) *(sync)* Keep partial lookups out of the registry index, and repeat them
- [`7190977a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7190977ab82aac09595857be9cacdc1c5c3280c0) *(software-center)* Find packages by their main part and their apps
- [`e8db2e4f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e8db2e4fccec17f21a99fbe47432d8830f93aeb9) *(shims)* Replace the copies an older Zoi left on Windows
- [`b393596d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b393596d6e0ee125e86c8a2c68363539e867aa60) *(transaction)* Recover first in exec, shell, dev, zoi-mini and the library
- [`e4721062`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e47210628391960fd57e9ab439a82965678dfc75) *(update)* Name every problem when finishing an upgrade fails
- [`e8e6ad4d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e8e6ad4ddfdff2c9d53b14d2f6917375832ba2ff) *(media)* Offer sticks with an open encrypted partition
- [`56ede4d7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/56ede4d7ef23b57c4febffa4d0c6992f40be3d19) *(doctor)* Name the finding as --fix does
- [`1dfefb0c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1dfefb0c3176a5f7fdb17612ef67ac2604ba9ac8) *(telemetry)* Forget queued events once telemetry is off
- [`e32d26ea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e32d26ea5ee2546afdd0d5a9a3c8dfff168c91d0) *(installer-gui)* Install with the button only
- [`65cc7df4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/65cc7df429fb0060617b6dfec4285c0191d4a9ea) *(software-center)* Take nothing away with Enter
- [`6fd73c61`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6fd73c616bfb96b7c5e84d2da842b313745a698a) *(transaction)* Leave old transaction logs alone until something changes
- [`0d8f3cc5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d8f3cc5fa8f8f1e3269dcf8bdfe49409d4fc2e2) *(system)* Look up one-time boot entries in the GRUB menu in use
- [`846d0816`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/846d0816ab7d3cb93739ca333f3b07e47cb7348a) Check updates and installs together, and finish the review fixes
- [`e11fbce0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e11fbce0b84eca63d8a57a00ea3b68f635adce2a) Lint and test on Windows and macOS after the review fixes
- [`fca3cda8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fca3cda8880c3a95f3d34e8eb00fe376eb7dceb3) Settle the review findings of the 1.40 merge requests [!174](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/174) [!195](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/195)
- [`062ea442`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/062ea4429d37bad838fe197c106c53a2a54a4279) *(cli)* Ask before risky changes, and say how to go on after an error
- [`07e2d233`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/07e2d233dc007f0b81a01d3810b8012ec264a969) *(installer)* Check disks before changing them, and clean up when stopped
- [`a7739b2f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a7739b2f86be1ca96c1f3d169c747208989410d3) *(kernel)* Keep the system bootable through every step of a kernel update
- [`5b758c0d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5b758c0d417f5c1d360e23a42acea4be0a5388fa) *(update)* Update everything in one plan, and downgrade from the cache
- [`de944695`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/de9446955d545c3949821fd26d5a5eceaa759f5a) *(sync)* Verify registries, never go back in time, and report progress
- [`e7d3713e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e7d3713e632be5c042fcdfd8143d86df8c73d9a2) *(resolver)* Resolve and index packages faster and by their full identity
- [`a32718f8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a32718f8ca1b6fc3583879dc8b496ea0008a7242) *(project)* Trust project code and databases only when asked
- [`0e9c025d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0e9c025d9f0454268b8f9c3dcf9f9cb790bb579a) *(lua)* Run recipe commands and archives the same on every platform
- [`c54c748c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c54c748c9590d557008777e46e41a64a62b63928) *(core)* Write files, settings and permissions safely
- [`8919644c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8919644c9b373959d6afcd65b4a0321a7cf03aef) *(core)* Read os-release the same way everywhere
- [`ffe8d269`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ffe8d269bd27575b045aa02390e4aaf5099b4eba) *(system)* Only take executable files for installed tools
- [`cc7a518c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cc7a518c7cfc56fddfbaaea3cfcafa813647d87e) *(system)* Replace the account files in one step, under their lock
- [`57c70d4e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/57c70d4eae9ae05a4c075f0945f7ced87544c432) *(update)* Count the directories an upgrade removes
- [`86c2ef6a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/86c2ef6a4e4752f3dde13d7a8b47c926d7d32a51) *(uninstall)* Plan removals from what is installed
- [`52da3311`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/52da331100e0365e3e40d60ecb4012541c131330) *(lua)* Name nested repositories in licence and doc directories
- [`d0cf7418`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d0cf74180bdf469f24656c2694322544e21747d4) *(package)* Keep empty directories in source bundles
- [`73b9ff1b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/73b9ff1b0aa2a0865c2cc844a3e18ef26f173853) *(update)* Find the installed sub-package of a split package
- [`a3f1eb08`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a3f1eb08a18dc294415cf06887eed393287a0e45) *(sync)* Follow a registry whose history was rewritten
- [`8be45bab`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8be45bab92f83f33a6b56e0a1d93a42fe154be46) *(installer)* Never change a disk that is in use or asleep
- [`23ee561c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/23ee561cf7d240fb473a9de8ba97d94306d71fca) *(package)* Show a silenced command's last output when it fails
- [`a71462f0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a71462f001fe983748204e134f6fefb6a0cb75ba) *(system)* Repair boot units older versions wrote wrongly
- [`8be2712d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8be2712dc1e7c51d186f5a787bab097a05fd6386) *(system)* Write the boot units on proper lines
- [`1b6bde70`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1b6bde70fea932ee7a0d1b920508bb1d026758f0) *(sync)* Call a registry by the handle in its repo.yaml
- [`9b358ae3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9b358ae34c39b85a3591c8d4f2259b458203f6b4) *(software-center)* Find applications without a catalogue
- [`45f77b6a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/45f77b6a86bb33b13643c3be638566e338759b2f) *(cli)* Say that commands are not in PATH only after installing some
- [`f35cf66d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f35cf66da5a8ffabe596ef2f6f7889298469e4af) *(installer)* Show the hints and the review in full
- [`b6038f1c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b6038f1c136ecd5e8c9fee3911e41116c07d96d1) *(install)* Keep the modification times files had when they were built
- [`d8bec063`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d8bec0636a70b940862ac179c99ccf489832b645) *(install)* Fall back to the previous revision's build when only the revision is unpublished

## [Prod. Release 1.38.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.38.0) - 2026-12-21

### ✨ Features

- [`e1d05d71`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e1d05d71a391debd8b002580b3ed3eaec28cb9d4) *(installer)* Desktop profiles default to GRUB
- [`32f2c4cd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/32f2c4cdf3c7e2586e6cef52ce1dc5db1c59c685) *(update)* Reliable updates, offline updates and reboot hints
- [`6ba10610`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6ba106108f2572dd992d90400308b6dde3cd3722) *(sync)* Search local data before fetching file lists, and cache fetched lists
- [`b0f42997`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b0f429974e4cae8ec9bbc09dcbebcde68c003367) *(system)* Reliable kernel fallback, boot counting and a quiet desktop boot
- [`82378f51`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/82378f512207a3c861965dc1844ad788f838eec8) *(installer-gui)* Show the live image's build when its os-release has no VERSION
- [`969b34aa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/969b34aa0f311effd204b7c30feed69526e0bfbf) *(installer-gui)* Finish the graphical installer
- [`71e11b39`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/71e11b399b5720b845afb19cb443260a7bcf1a9b) *(installer-gui)* Build, run and test it from the Justfile and configure, outside CI's checks and releases
- [`09ee6ecd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/09ee6ecdac5c2382ad228b0ae479e9aecfbf474e) *(installer-gui)* Add a work-in-progress graphical installer, outside the workspace for now
- [`5da2c4c9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5da2c4c983acb9a95b169eeef337eed15d343357) *(installer)* Add the Plasma and GNOME profiles, and let profiles choose the network
- [`515fe919`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/515fe91931b4f13c57eab3df306afe828bdc4bd1) *(installer)* Report the installation's progress through a sink, for other front ends

### 🛡️ Dependencies

- [`a830fbbf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a830fbbf77109bc3c463f1037b1320757cd10560) Update

### 🩹 Bug Fixes

- [`56641b16`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/56641b16c1d2726d8c3256fbd689f562b47293fe) *(installer)* Stop naming systemd-timesyncd in the NTP question, as desktops use chrony
- [`be8a449e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/be8a449e31fb935770f9fb611137de0afd4e5e21) *(ci)* Accept the 0BSD license
- [`0e3047dd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0e3047dd2561872fc15053639a6649bdadbb9013) *(system)* Join users to wheel only when system.lua declares it
- [`be038e1d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/be038e1d7b685573a421a6823e8eabf3701414ff) *(installer)* Publish zoios-installer to crates.io
- [`953d4279`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/953d4279baab478aff1f54732db3279e33d2d996) *(system)* Title boot entries with the system's name, keeping their spaces
- [`071cf4d6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/071cf4d6df84781892e45885793d4917fa279abb) *(system)* Pick the installed NTP service, and keep systemd-resolved while NetworkManager uses it

## [Prod. Release 1.37.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.37.4) - 2026-12-19

### ✨ Features

- [`9c74bd11`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9c74bd11f4026c59843f8e7b8d10f09d3cb6bd0f) *(package)* Verify Minisign signatures on recipe sources

### 🩹 Bug Fixes

- [`43f749e5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/43f749e5d20ffd159b7a0299b81ceb2459acad91) *(system)* Give users subordinate ID ranges, so rootless podman works

## [Prod. Release 1.37.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.37.3) - 2026-12-18

### ✨ Features

- [`001e1e8b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/001e1e8b00153b9ded0f28dad364a239e865b9f0) *(sync)* Install the AppStream catalog a registry publishes, for software centers

### 🩹 Bug Fixes

- [`e47ebdf0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e47ebdf0bf9ed8daa3c74bf8c3d68f59ac8a703a) *(daemon)* Give PackageKit 1 ids that name sub-packages, so software centers match AppStream apps

## [Prod. Release 1.37.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.37.2) - 2026-12-18

### ✨ Features

- [`6861c903`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6861c9034ea3af6500e973a78fbdd2b59a72c17f) *(core)* Let a recipe ask its CI build job for a longer timeout

## [Prod. Release 1.37.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.37.1) - 2026-12-18

### ✨ Features

- [`f55cc620`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f55cc620338fb19af7878fab526fb7b8c86c6975) *(show)* List each sub-package with its commands and mark the default ones

### 🩹 Bug Fixes

- [`9ae9e881`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ae9e8818fb46f0f277db3e370017a70c2ecc00d) *(installer)* Leave AppArmor off when its default packages are not in the registries

## [Prod. Release 1.37.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.37.0) - 2026-12-18

### ✨ Features

- [`a6e357fc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a6e357fcdcb98b768127346639af37eb3e2131e8) *(installer)* Set up Secure Boot and AppArmor, seal the TPM2 last
- [`678e7130`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/678e7130d18a9ae1e65f19b12463e18af6c9728d) *(cli)* Add zoi system secure-boot status and sign
- [`af9da73e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af9da73ec992420b499c79d70f5870d6b9adf45b) *(system)* Sign a boot chain that boots under Secure Boot
- [`2c2ab23a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2c2ab23a024931710d8fe0752742a74ce0cdab5e) *(cache)* Show the size of the archives and of all caches in cache list
- [`ed99e58f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ed99e58f0e0a3536c8f2f80af6efd96f8bd86f51) *(man)* Cache pages fetched from the registry for each package version

## [Prod. Release 1.36.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.36.1) - 2026-12-18

### ✨ Features

- [`444e9421`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/444e9421d8dc8a56a996b00a17453455a54f936f) *(installer)* Install offline from a package set on a USB stick
- [`5587bfe1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5587bfe1529abb570cf90838fb2235307283cffc) *(install)* Install offline from a package set with --archives
- [`c1337b05`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c1337b05310e7c201dcb73961121e137f6709704) *(cli)* Download a package set's whole dependency closure
- [`8cc12f15`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8cc12f159f48a78082facecc8dfd05887f204671) *(sync)* Write the synced registries into an offline package set

### 🛡️ Dependencies

- [`5f89a4a6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5f89a4a6657df6d0d602ba8d031566f095cc79f1) Update

### 🧪 Testing

- [`42dd8732`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/42dd8732c325c4acf2583f9386c119e69c319a52) Give each offline set test its own keyring

### 🩹 Bug Fixes

- [`870f4115`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/870f4115950b4a507b89871b363b30bdaac0564c) *(installer)* Build on Windows again
- [`26134177`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/26134177dbd99f37fe784b0bd929ce2599ff2862) *(core)* Read only Git refs and commit IDs when recording a repository's head
- [`bc4c13d3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bc4c13d3ddb01e6a86fb9e32ee3b95e0331b9c62) *(install)* Only warn about missing libraries of packages that are installed

## [Prod. Release 1.36.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.36.0) - 2026-12-17

### ✨ Features

- [`5da75583`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5da7558326b8cc53dc07c56c8be5991194da62ba) *(package)* Build with default hardened flags registries can change
- [`af17f667`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af17f66770db2dd20a077f7a0b82055e2bcc0a6f) *(installer)* Partition by hand in cfdisk with tailored instructions
- [`ec7edd4e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ec7edd4e6108b225eb914f575f66af0d0901ea63) *(installer)* Install across several disks with RAID, or with /home on its own disk
- [`529f6875`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/529f687505e1f5bbb6c3f54da10994cabcdda73c) *(installer)* Install beside other systems in a disk's free space
- [`5284e7f7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5284e7f7f58123352fd0cf264f31c7ad8a9889db) *(system)* Put systemd-boot entries on an XBOOTLDR partition
- [`37e007e9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37e007e97b74b468b13e385eaae2f1a5054777b6) *(installer)* Offer unified kernel images with systemd-boot
- [`6f1ddac5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6f1ddac56118eba50f774734ce3e4b75dfe70054) *(system)* Build unified kernel images for systemd-boot
- [`8230f51c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8230f51c5126993ddee7211c98991c41822ef03a) *(installer)* Offer TPM2 and FIDO2 unlocking on Parlex
- [`aa520506`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aa5205062fe5257d9346374633a47f761d8ac156) *(installer)* Unlock LUKS with a TPM2 or FIDO2 key where the distro supports it
- [`586ec6cf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/586ec6cf1ca159ff5e6612c3f741829e997835e8) *(installer)* Choose among the kernels the distribution offers
- [`89a53f29`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/89a53f29d0e850f53d42a0206627a0614884ba7a) *(installer)* Offer LVM on the root disk, also inside LUKS
- [`b2033170`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b2033170ade0b401e2cc6ceb2cb8cb4e1f172437) *(installer)* Offer a swap file beside zram
- [`c5ac0a56`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c5ac0a5691750ec29c39482381f42780459db853) *(installer)* Encrypt saved credentials with a password
- [`920a99fa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/920a99faece3cbd7fc3ea92556f94a84ae473e90) *(installer)* Run custom commands in the new system after installing
- [`003eb58c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/003eb58cdb1c3af9f4d58fd847f93f8d9ecfcc8b) *(installer)* Show password strength and ask before taking a weak one
- [`0574c684`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0574c684492cdba0331dfd0b0d37ee1e01624591) *(installer)* Add users to supplementary groups
- [`37cc6c09`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37cc6c09328d1ff10800adb6e737304e48b93bfc) *(installer)* Choose btrfs compression and Zoi's snapshot policy
- [`77f319de`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/77f319dec64dd15f2b88f580a76425279638b5c4) *(installer)* Confirm destructive disk changes with a review and countdown

### 🛡️ Dependencies

- [`c1bbcd46`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c1bbcd4618a59e59747477c01a9d6111d927b8a6) *(installer)* Take GPT partition types from the gpt crate

### 🩹 Bug Fixes

- [`71c9691e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/71c9691e8d8716063fa24271d0490e31c96bfe4f) *(installer)* Use the right XBOOTLDR partition type beside other systems
- [`934fa7ad`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/934fa7ad3d10ca4dbe057ac413991548d39aae83) *(core)* Write the system lockfile as root after a system install

## [Prod. Release 1.35.9](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.9) - 2026-12-17

### ✨ Features

- [`2657af9e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2657af9ede4d10ef89442e75c3f1ecc13af1d987) *(cli)* Offer to install the package that provides a missing command

### 🩹 Bug Fixes

- [`af04a9bd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af04a9bde971df307dfc1f08cd91784fc9bde18d) *(package)* Let sandboxed builds load the registry's lua-utils
- [`c2729ec5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c2729ec5823d45724a27310f91e6caac96567532) *(cli)* Suggest only swapped letters for short missing commands
- [`07ebbecd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/07ebbecdf32954e87e46cacfeaa3eafc60b77032) *(utils)* Keep the modification times of read-only files copy_dir_all copies

## [Prod. Release 1.35.8](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.8) - 2026-12-17

### ✨ Features

- [`7f593754`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7f593754e7b8e1e5fa412ae5a3e449104ac7746c) *(lua)* Load shared modules from a registry's lua-utils with REQUIRE

## [Prod. Release 1.35.7](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.7) - 2026-12-17

### ✨ Features

- [`9b749ccd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9b749ccde07a77236dcc636c5f2bb0417930e0b6) *(release)* Publish SHA512SUMS and SHA256SUMS instead of checksums.txt

## [Prod. Release 1.35.6](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.6) - 2026-12-16

### 🩹 Bug Fixes

- [`2a3c6f32`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2a3c6f32f13ba98d7bf7386a97068dafad5b3ffe) *(package)* Try the next URL after a source with a wrong hash

## [Prod. Release 1.35.5](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.5) - 2026-12-16

### ✨ Features

- [`8f93da37`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8f93da37b17cb2314b68bf88201716a6fe0f33df) *(resolver)* Move packages into a sub-package with sub_replaces

## [Prod. Release 1.35.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.4) - 2026-12-16

### ✨ Features

- [`ba9e6af6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ba9e6af6a7954ad6d6989beb25c3d9c59cf6d805) *(tree)* List every kind of dependency, and only count them in show
- [`edd321d4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/edd321d4585595c0d36f11f53b35ede2dec62a34) *(install)* Keep the sub-packages of a package on one build

### 🩹 Bug Fixes

- [`44f0193a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/44f0193ae466446e2ad2495a7af4b33c7eeac0d9) *(tests)* Set keep_siblings in the project install arguments
- [`ae925fa6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ae925fa6edb25aee9f4ae58e0a676e01c2936389) *(security)* Confine the manifest of archives zoi man downloads

## [Prod. Release 1.35.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.3) - 2026-12-15

### 🛡️ Dependencies

- [`d1348f49`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d1348f493aa00e1aae67c47561fb3abf0bd17379) Update

### 🩹 Bug Fixes

- [`62d12778`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/62d12778d467666df45fdd9fbf1dc3422489ce7d) *(installer)* Use the right BIOS boot partition type, and tell dracut where to write

## [Prod. Release 1.35.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.2) - 2026-12-12

### 🩹 Bug Fixes

- [`b1361fd9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b1361fd9d85c5b5cd0d4d7055f3043fefed9bb4c) *(package)* Warn instead of failing on source keys that have expired since
- [`d5e490e9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d5e490e970c703dd1dfad7879270bb9f1a26af51) *(system)* Keep the password set in system.lua instead of expiring it at first login

## [Prod. Release 1.35.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.1) - 2026-12-12

### ✨ Features

- [`72b0a84f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/72b0a84ffd5d89c5cf927e3f3a6cdf68d67fd392) *(install)* Let conflicts name a package of one repository with @repo/name

## [Prod. Release 1.35.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.35.0) - 2026-12-11

### ✨ Features

- [`b2ac2291`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b2ac2291b82e04fc9a281f45c94c0ee00cce8308) *(package)* Detect provided and needed libraries at build time and resolve them
- [`465681b0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/465681b07c4f8ee9823916df8b9eaa9f0cd84e51) *(system)* Btrfs snapshots before system changes, bootable and restorable, and debuginfod
- [`2561f196`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2561f196b29af22f1733a28a94ae5551f86bdf84) *(install)* Run global hooks once per transaction and overlap downloads with installs
- [`f7f5363e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f7f5363e5b5ee8b14946d17845cd03bf1bdfcb40) *(solver)* Lock kinds, suggested fixes, boolean dependencies, recommends and supplements
- [`3703189c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3703189c9d2135dd9e7ad6c595c3da167348c5cc) *(package)* Fetch, verify and unpack declarative recipe sources before prepare()
- [`4a1f1bed`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4a1f1bedc0a3e97f584fa1d8a9c5b2fb9cd6debd) *(sync)* Sync from a signed per-platform registry index
- [`30fd6bbe`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/30fd6bbe9906f96aaeedae5258a7c1beb6c300d9) *(resolver)* Keep recipe evaluations across runs and look up unknown names in the index
- [`f277ee17`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f277ee17315a58ff4a3f85e4338618a6d2615dd0) *(store)* Index installed packages in the local database
- [`ad022181`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ad0221817bc1c91459eb6410db59619a18df337d) *(install)* Stream pool objects into place and write system files by atomic rename
- [`4500167e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4500167e21082d1a10f1494dd2513f3af047ddd8) *(download)* Use HTTP/2, stall timeouts with resume, registry mirrors and a download_jobs pool
- [`dbedb810`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dbedb810a93bf9ec7ed047f9a10d9cef8e03f128) *(db)* Reuse read-only connections, migrate only when out of date, and cache per-run reads
- [`d4b8e821`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d4b8e8215ae4600c7f414e60b31c444cb59e7ce6) *(sync)* List installed packages with updates after zoi sync
- [`3773e410`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3773e4109072189418205637a14b96e7ef81ba45) *(man)* List a package's manual pages with zoi man --list

### 🛠️ Build

- [`3c7ffcb1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3c7ffcb130a704578435657220494ce3046aef23) Remove the Nix flake

### 🛡️ Dependencies

- [`7fc2470f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7fc2470fa9909ebaa14e2b324b430cec171b87d6) Update
- [`e469bae7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e469bae7a6742ac87afa6a658227907e3fe2348f) Drop unused zoi-uninstall from zoid and serde_yaml from zoi-install

### 🩹 Bug Fixes

- [`e6dd0345`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e6dd0345cc078118c7118ca4d2ecd39bf8a7ea45) *(uninstall)* Count only dependents installed in the dependency's own scope
- [`5397d788`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5397d7883711ce4589873180ae5ba154d7906d04) *(registry)* Accept new advisories without an ID
- [`0f0cff29`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0f0cff29916f7dae62f95becfc1b3fefea2eceb9) *(install)* Install, list and remove local archives and split packages correctly
- [`c6e83444`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c6e83444784e9588027146275abb0a7fe77e18b9) *(project)* Make lockfiles portable, tasks cache correctly and exec clean up after itself
- [`a210efed`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a210efed82d8e1417fd0191f79e0e263e784f7e0) *(package)* Close packaging security holes and build what was asked
- [`f1dcdebb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f1dcdebbf7e9d7ef53a90ede255dd96eb07b22da) *(exec)* Install only required dependencies, and find programs a package keeps in usr/bin
- [`076e0a8e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/076e0a8ef2f2af6fec837f23464f7d5a44db43bd) *(install)* Give every way of installing the same host checks as zoi install
- [`399cab84`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/399cab8438a9c70fd1d7a08905ab6559d7760d83) *(man)* Take a package or a page, and lay registry pages out as man does
- [`f5b3213b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f5b3213bbccf460b383732a63233298f2d851978) *(man)* Show any package's or program's page, installed or from the registry

## [Prod. Release 1.34.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.34.1) - 2026-12-10

### 🩹 Bug Fixes

- [`a6114337`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a6114337cf7e9fe8bd8dcf5ed1e6d90cd17382b9) *(system)* Find kernels named after their package, and fail installs that find none

## [Prod. Release 1.34.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.34.0) - 2026-12-10

### ✨ Features

- [`afd37052`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/afd370526d43ea72afbf80850b66784aa9ba8066) *(service)* Manage the services packages ship, and set services up at install
- [`ab11c40c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ab11c40cb4d321688bab45f6e47191d5600ff3a1) *(installer)* Offer Limine, and use Zoi's GRUB menu
- [`7ee3bd20`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7ee3bd2027d028b287652edc58684ff0b6e4c4cf) *(installer)* Add zoios-installer, a guided installer for ZoiOS

### 🩹 Bug Fixes

- [`37394c3f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37394c3f379a832ccb9c86175a8390f2884f866b) *(build)* Build Zoi for Windows again
- [`51f9c3a8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/51f9c3a8b40282dc86d380346ac0000ec60aa830) *(registry)* Refuse an advisory for a package name several repos have
- [`16286d89`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/16286d897b6e538f0691230e96afa571dde2dfd1) *(daemon)* Find every dependent when PackageKit removes a package with allow_deps
- [`18d619e2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/18d619e2035bce96014235ba1c015cdef80d5b6c) *(install)* Give a fallback build its own recipe's dependencies
- [`b1e4f633`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b1e4f6334b90c9513c98503440ad616a3b870ad3) *(mini)* Pass -y to zoi-mini uninstall
- [`98824b70`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/98824b70857eff081e260ea5c1191adf38e60043) *(package)* Stop requiring gpg in zoi doctor and the Docker build container
- [`f382609a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f382609a65ffd653a09f9d2c069b6a284b154083) *(project)* Make zoi.lua projects, the shell hook, run, exec and plugins work as documented
- [`d0546a7f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d0546a7faea34667252e8b8623411a1435aa2654) *(update)* Keep reasons, pins and links right across upgrades, and roll back what was chosen
- [`d6529497`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d652949731fd1b27f8bbaae37ec908275123f81e) *(install)* Install and remove only what a package owns, as root where it must
- [`7115c1c2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7115c1c2d898ef8429a34b7cb3f572ff1c13a49e) *(daemon)* Honour PackageKit transaction flags, filters, cancellation and package ids
- [`b9eed710`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b9eed7105592d1abe902de678b0913bfdac504a9) *(system)* Make apply and rollback cover the whole system, and keep boot work in its root
- [`b3e52a94`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b3e52a948eb796257901cc918d9a2243845b3c8e) *(package)* Build what was prepared, and keep builds off the host and the store
- [`d34570b9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d34570b90cca570d91f81d09706064c2134cfcec) *(sync)* Keep registries trusted, cached and in their place across sync modes
- [`dec23967`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dec2396735e75b5c941e7590272e370c28681a87) *(installer)* Quote the commands run in the new system, and check config values
- [`4d2582c9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4d2582c95c71fbf705465817dc3f45e72c5f1eab) *(system)* Write working GRUB and Limine boot entries
- [`013b3c50`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/013b3c5007e78d1f82427e0eb36c4f5c12b2c6e3) *(build)* Accept a comma-separated list in configure --with-bin
- [`757aede0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/757aede097e7595c554bf55a03cd3ea0a3260c0e) *(cli)* Show split packages once in search and list --all
- [`49fc61b1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/49fc61b11d29917621f7aae1b6bdda58d037dce9) *(system)* Write boot entry paths as the bootloader sees them
- [`b6723742`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b672374231a53bfab02b29b808ba1ac0f74a7ec4) *(config)* Trust every built-in key for the official registry

## [Prod. Release 1.33.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.33.0) - 2026-12-09

### ✨ Features

- [`337225c3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/337225c38d9851bac874ad801bd2f74d190474b8) *(transaction)* Detect and recover interrupted transactions
- [`eda8b3a5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eda8b3a5b076f232a7b22fea3e71aa97c28612be) *(sync)* Require signatures from registries that publish keys
- [`a0a9a1d0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a0a9a1d00f97d25d6b2b31771930af26520afed6) *(package)* Add zoi package lint, checking built archives

### 🛡️ Dependencies

- [`d3fa0eb7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d3fa0eb7aa0e5fda5e5850786a2a07da077974df) Update

### 🩹 Bug Fixes

- [`6d241597`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6d24159796bc370801c9b039bfbfbe5a3fff1cfb) *(install)* Stop after a failed dependency, and fail on failed post-transaction steps
- [`bb4e3a5a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bb4e3a5ab93e5812fdcd82d63c799d3deea52b4c) *(install)* Order solver versions like updates, and reject bad requirements
- [`f2a7e4fd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f2a7e4fde171e5cfed06fd0df365ee5abb92e00f) *(audit)* Match advisory ranges on package versions, not semver
- [`e4a7b5a1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e4a7b5a129a0f6e3d39a53656c9a10cc3cdf8a6e) *(update)* Remove the files a new version no longer installs
- [`73431c28`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/73431c283cd6c1ba9cd058442d2a6f27944e1348) *(provides)* Find files by absolute path, and point to zoi sync for file lists
- [`48c8cd6d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/48c8cd6d7c7ed6b569351fb89375c95131c1f086) *(deps)* Build with walkdir 3, whose metadata has its own types

## [Prod. Release 1.32.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.32.1) - 2026-12-08

### ✨ Features

- [`92d3a433`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/92d3a433e2c0508c2b25ec6fe398342002a7fbb6) *(pgp)* Sign standard input and write armored signatures to standard output

### 🩹 Bug Fixes

- [`3a571fbd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3a571fbd248572b7ba4957e18b23420b99ad3fbf) *(uninstall)* Remove the completion links of completions a recipe staged

## [Prod. Release 1.32.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.32.0) - 2026-12-08

### ✨ Features

- [`3f8a0807`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3f8a08074495e85919d3c73d334347ba407f206f) *(core)* Give sub-packages their own zoios and scopes

### 🩹 Bug Fixes

- [`5151a294`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5151a294326a6678cfbdcc7d560c9ca33d67e61a) *(install)* Install the sub-packages of one package one at a time
- [`0870dee2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0870dee28e1a99862fae40dfd6fca5fc4d74d9f3) *(install)* Leave unversioned development links out of private library installs
- [`201f1c0b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/201f1c0bff3f615ad81cc71e42babd3119effac9) *(uninstall)* Never treat package store files as shared, and show the real path of kept files

## [Prod. Release 1.31.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.31.0) - 2026-12-08

### ✨ Features

- [`667e1161`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/667e1161be2ccd4b87fc1040c7e5976ee9b628d8) *(package)* Install a build's dependencies as one set, with summary progress
- [`e1abd42b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e1abd42b7f63b2bb09e15902670ee4ef0469c620) *(install)* Download and install Zoi dependencies in parallel
- [`e71f84b1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e71f84b1f438238a6cfd8ecd9f42a0eeada48dfc) *(install)* Check every library's symbol versions where programs load it
- [`85754f70`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/85754f708f1ccd8606e2c84b5047aa828248bb38) *(install)* Install ZoiOS-only libraries privately where the host lacks them
- [`160eafbd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/160eafbd18f046a5d024b4a892e916d59a6d0ea3) *(package)* Add zoi package abi-diff, and read ELF files with goblin

### 🩹 Bug Fixes

- [`a4ad0b4e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a4ad0b4ed3742153a6058f0ca056b757caa6428f) *(package)* Keep pure sysroots on disk and remove them, read-only directories included
- [`335c5a27`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/335c5a27d0ed196c4c7bb9105bc96dfc1f75ab27) *(install)* Install Zoi dependencies as many at a time as zoi install
- [`9ffbf7a6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ffbf7a63ae8309f847a574a92ce99eeabb45035) *(install)* Unpack pool files the installing user can read
- [`79b0747b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/79b0747be33caa685df518d27845971f6439e134) *(install)* Never escalate into the real system while installing into a sysroot
- [`a9e3c855`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a9e3c855c9c0aa5c2217f7bbdd4a5eb4a41faef0) *(build)* Find the repository's .env from every build script
- [`3256560f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3256560f3918337a1a5603f426b65b8d80341c58) *(install)* Report versions whose archive is not published yet before installing
- [`89d88420`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/89d88420ebf05d8c0b96df664747e12ac15c75b2) *(package)* Bind only the Zoi binary, read-only, into pure build sandboxes

## [Prod. Release 1.30.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.30.1) - 2026-12-07

### 🛡️ Dependencies

- [`296dd50f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/296dd50fe2f671685922b7ee63522f0c38229edc) Update

### 🩹 Bug Fixes

- [`5afe265e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5afe265e27d21da705dfb953aa1e75e75bbfce44) *(lua)* Give a recipe with only release channels the version being evaluated
- [`a171dd5c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a171dd5c599f743ed8f2e91ac7ed4c8ccdc5af0b) *(update)* Keep the running kernel only when a ZoiOS kernel package is updated
- [`2c6b6fa0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2c6b6fa0a74ed7abfeb11b7bb5d00e2c0fe62985) *(install)* Offer a requested ZoiOS-only package's host equivalent as an alternative
- [`4c55e358`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4c55e358931331cf1c820846e92a46ebeb251b81) *(core)* Expand ${usrroot} paths without a doubled slash
- [`8e20953e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8e20953eda815e5bfc9ac270e3d5351ea16c359b) *(install)* Show sudo's password prompt during a system install

## [Prod. Release 1.30.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.30.0) - 2026-12-07

### ✨ Features

- [`e605cc30`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e605cc30f03b8d376c3479654c323858ae85422b) *(install)* Check hosts more closely: compat() in recipes, host-provided deps in zoi.lock, glibc symbol versions
- [`8fdb99b8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8fdb99b8e904302ff7c921a1fa14f5bf43e8365b) *(cli)* Complete versions and release channels after name@
- [`36393ab4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/36393ab4fae42be8a81e417daf27eaf18ee5dc12) *(cli)* Complete package names with their descriptions in zsh, bash and fish

### 🩹 Bug Fixes

- [`722abb57`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/722abb576101a0dd7eaab8cc7d93d52ec226bd61) *(install)* Point a user install that writes system files to a system install
- [`f16e5db4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f16e5db484e550d4591447bac4fe69a6db566105) *(install)* Lay out the ZoiOS-only error readably, and name parents as users do
- [`5bb62fc4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5bb62fc42522693b72dc8b1d8c8cd4c894bba688) *(install)* Reuse a dependency's install in a scope it allows
- [`57cfdd70`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/57cfdd70564ef042b777afe0b28401cb24aafc6e) *(cli)* Complete sub-packages after the colon, from the Zoi being completed

## [Prod. Release 1.29.44](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.44) - 2026-12-06

### ✨ Features

- [`cb218849`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cb2188496067e326a17f3ce8352fccac6fcfc252) *(install)* Let a host system provide ZoiOS-only dependencies itself

### 🛡️ Dependencies

- [`5b9ce0f9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5b9ce0f90f140ba657d7073c09bf08775211ea8e) Update

### 🩹 Bug Fixes

- [`f73d0d4d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f73d0d4d800b27ad56b83169e5b3f9fb88118c30) *(lua)* Treat a recipe without zoios as working on every system

## [Prod. Release 1.29.43](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.43) - 2026-12-05

### ✨ Features

- [`3268f7f5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3268f7f5295372da9755ea28779c319755758238) *(registry)* List license, links, tags, commands, platforms and build types in packages.json

### 🩹 Bug Fixes

- [`c0fc5236`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c0fc52364b0b82773b742728d2a5d4a9ac7756b7) *(install)* Look up archives in the host's registry when installing into another root, and stop on a dependency cycle

## [Prod. Release 1.29.42](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.42) - 2026-12-05

### 🧪 Testing

- [`aa5e01b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aa5e01b724daca58e09f9a5b3bd8501a2ce7be02) Expect bundles named after the full version

### 🩹 Bug Fixes

- [`9d5ea398`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9d5ea3989173073430d305c0cbef457265998112) *(package)* Run --test inside the build instead of building twice
- [`203d305d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/203d305d3209440a3aede37eb83f1a8597aba376) *(resolve)* Find a registry synced as root when installing into another root

## [Prod. Release 1.29.41](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.41) - 2026-12-05

### ✨ Features

- [`2c7656bc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2c7656bc4de2bddfc601b3a9771adb4f820c2dc2) Fall back to version-named archives until a package is rebuilt
- [`917e7054`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/917e7054af8c808532af929cce3ebb0ab7906d72) Pin a package build with @name@version-revision
- [`91d1682e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/91d1682e627c78cbdf559cdec943c335e441c3ef) Keep each build in its own store directory, named after the full version
- [`00f055a3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/00f055a3d0eb0ae2afdf27cd4f871b487c60b89b) Name archives and URLs after the full version, [epoch_]version-revision
- [`8e4023ee`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8e4023ee71e409006fa2e26a25b0827e9261b599) *(pgp)* Prefer a post-quantum signature when one is present

### 🩹 Bug Fixes

- [`a66702b4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a66702b4214771f2b97b34f6a30cfd82c678e438) *(update)* Only update to a newer build, ordered by epoch, version and revision

## [Prod. Release 1.29.40](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.40) - 2026-12-04

### ✨ Features

- [`001ef5e6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/001ef5e605650c9610d6f151234201d128910b13) *(pgp)* Post-quantum release signatures, verified by zoi upgrade
- [`7f546d19`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7f546d196858b4313a93a5318545bc918f5ef0ee) *(pgp)* Sign in-process with Sequoia and support post-quantum signatures

### 🛡️ Dependencies

- [`0a9ed710`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0a9ed710155ff8ad38dfc08a864acf1ec012bdc3) Update dependencies to their latest compatible versions

### 🩹 Bug Fixes

- [`d2200908`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d2200908e0839b1416a95654ae139fbe2044da60) *(package)* Strip before relocating ELFs, and refuse misaligned binaries
- [`ea75a295`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ea75a29595a39ad59348647992402bf7335abaaf) *(install)* Fetch the checksum again when retrying a mismatched archive

## [Prod. Release 1.29.39](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.39) - 2026-12-04

### 🩹 Bug Fixes

- [`b1a15706`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b1a15706ac1e9a18f51e1c5305b3e79022824c28) *(build)* Install only required build dependencies, not their optionals

## [Prod. Release 1.29.37](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.29.37) - 2026-12-03

### 🛡️ Dependencies

- [`d9491a90`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d9491a9054c469745ffaf69a958e409823d345f0) Turn off default features and enable only the ones Zoi uses

### 🩹 Bug Fixes

- [`ff433c51`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ff433c51072b994e8bcb682b588eaef08984eb60) *(install)* Resolve only runtime dependencies for an install

## [Prod. Release 1.29.36](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.36) - 2026-12-03

### 🩹 Bug Fixes

- [`52212481`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/522124815865a41d1c7f96cfc5ce680cb551846a) *(sandbox)* Keep build sandboxes' /tmp on disk instead of in a tmpfs

## [Prod. Release 1.29.35](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.35) - 2026-12-03

### ✨ Features

- [`ce43af3d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ce43af3d06ee538212ddd33194033fd72e98f71e) *(sync)* Clone registries shallow, and add --full-history
- [`7b32e6df`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7b32e6dfd14cc66e209c7545a76150d00bb3c053) *(install)* Build with a package's last published version in --pure sysroots

### 🩹 Bug Fixes

- [`a3209088`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a320908802ab70657d3352b1571a11b89f423176) *(install)* Skip dependencies that are already installed exactly as resolved

## [Prod. Release 1.29.33](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.33) - 2026-12-03

### 🩹 Bug Fixes

- [`4a08c418`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4a08c418cc505ec4ef3a669ba4c7ab556bc8e061) *(install)* Link only the installed sub-packages' programs from an archive
- [`c6b6d89a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c6b6d89a82ad46e889bb2e42f33350476325969d) *(sandbox)* Give build sandboxes the host's DNS configuration

## [Prod. Release 1.29.32](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.32) - 2026-12-03

### ✨ Features

- [`20d368fb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/20d368fb8a69e623f4efb3730af40966f4d5f838) *(package)* Add zpa = false for packages distributed only as their package file

### 🛡️ Dependencies

- [`af5eb612`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af5eb612cf459f9c2d532d45fe65162a85d57a2b) Update

### 🩹 Bug Fixes

- [`8a7fee78`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8a7fee78ca848ee6395c0b983f7282aadab44be6) *(package)* Run all of a --pure build inside its sysroot, and add --keep-zsa

## [Prod. Release 1.29.31](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.31) - 2026-12-01

### ✨ Features

- [`b402e445`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b402e4454ac9bc0e9b89d2a4a34743d96aff69cd) *(update)* Move installed packages to the package that replaces them, and offer to remove obsolete ones

### 🩹 Bug Fixes

- [`bd1522fc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bd1522fc63f4e34e885e1bae25eb53c0c4c08922) *(install)* Pass the package by reference to replaced_manifests, and document the obsolete.yaml structs
- [`901dae14`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/901dae14da077797d59fdaa35f72de288a19cc39) *(install)* Tell installed packages of the same name apart by repository
- [`517adfd4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/517adfd49865ff2234d29b81444879836a3b238e) *(resolve)* Read @core/python/six as six in the nested repository core/python, as manifests and lockfiles record it

## [Prod. Release 1.29.30](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.30) - 2026-12-01

### 🧪 Testing

- [`1932366c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1932366ca55333ee1d7dd52b2ef223da78e4ba47) *(package)* Check build()'s output with cmd(), as Lua's io library is not available

### 🩹 Bug Fixes

- [`97ea1754`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/97ea1754af1e6f139de0effb0bb4c84a52018ed1) *(package)* Copy the host's registries into a --pure sysroot, so its packages install from their archives instead of being built from source
- [`8325c62f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8325c62f5a7ed3477d4b9ecf7933c7e7dc000033) *(system)* Copy each registry from the host's system or user database, whichever was synced last, so distro build works as root
- [`78037474`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7803747444da32a61a906489a8796a4ec36d9780) *(package)* Run build() in zoi package test, before package()

## [Prod. Release 1.29.29](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.29) - 2026-11-30

### 🎯 UX

- [`ad7efafc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ad7efafc3a4501625837174134f9fafeb3aa71eb) *(update)* Say what succeeded instead of a bare 'Success:'
- [`1a48fa77`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1a48fa7785080a7c3d8df5380b5a94aa11d4ab37) *(system)* Say no filesystems are declared instead of an empty table

### 🩹 Bug Fixes

- [`520b5e3d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/520b5e3d1c0b074d0405acc29207582879dafb88) *(install)* Keep changed configuration files outside the store, saving the package's version as .zoinew, and replace symlinks pointing outside the root
- [`9b45729c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9b45729c4ed55663ff47a7336498fb52561c1341) *(update)* Only install the package being upgraded, not every dependency it already has
- [`c9cadb43`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c9cadb4378228f3939ef897ca75f4c15c448b2ba) *(system)* Refresh the target's registries from the host on every distro build, not only the first
- [`e95fa2b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e95fa2b741c27e34545f77b4dfb75d39db4d740f) *(package)* Stage zcp, zln and zchmod in zoi package test, so test() checks the files the package ships
- [`5f30cc5d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5f30cc5d5e580b7fb31a677366d14d7e966d7eaa) *(install)* Make test binaries executable now that only executable files are linked, keep failing on a directory at a shim path, and never let rollback replace a program with a shim

## [Prod. Release 1.29.28](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.28) - 2026-11-30

### 🩹 Bug Fixes

- [`b2f1d407`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b2f1d407ceaa9f0a52518499bc5e0cd35a78b606) *(install)* Never put a shim over a program a package installed itself (it replaced /usr/bin/starship), and only take executable files for a package's bins
- [`559e998c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/559e998c83361490a6a66f177f4422f280dff14d) *(plugins)* Create the plugin directory only when writing to it, not on every run
- [`4611f786`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4611f7863a84c251df407bc44dec41106cd0bc7e) *(system)* Give the distro chroot shell the terminal, so it has job control
- [`e3154dd8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e3154dd873d1828d77fb3124c865e7a3d7cbe240) *(install)* Keep pristine copies of backup files in the package's version directory instead of next to them, which filled /etc with .zoiorig files

## [Prod. Release 1.29.27](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.27) - 2026-11-29

### ✨ Features

- [`887f4ba7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/887f4ba7cd62f20d9cf0a75b5834d8a87f2918cd) *(install)* Per-sub-package conflicts and backup (sub_conflicts, sub_backup), name:sub conflict entries, and conflicts checked both ways

### 🛡️ Dependencies

- [`233fab71`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/233fab71f4b3401b74955023f85de2012abd84b5) Update

### 🩹 Bug Fixes

- [`4e7d73ee`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4e7d73ee9f20fda94a49fb383d56b9945cf50820) *(system)* Build a generic (--no-hostonly) dracut initramfs when building into another root
- [`1008a04d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1008a04d98006c899fe6d92bea5d9004d52d9553) *(install)* Check ZoiOS constraints before scopes, and list every offending package with what pulled it in and the host system
- [`467ca9d7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/467ca9d753b48aa4da08c12006c365f44670bf71) *(system)* Run commands in a target root through Bubblewrap, so /dev, /proc and /sys are never left mounted on the host
- [`a40b4515`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a40b45158ecd4dd50516d595d5008478c25cb1bb) *(hooks)* Skip the desktop-database and font-cache hooks when their tool is not installed
- [`af2f7e73`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af2f7e73b393a05a94a2608b4fa1ac1a7ae69b53) *(system)* Run hooks for the settings files after writing them, so the initramfs gets the console keymap and locale
- [`63f0c36c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/63f0c36ca03aa71ae08e4d8f6f878ee8318bd724) *(hooks)* Trust hooks of split packages whose sub-packages were all verified; only manifest.json was read, so they always asked

## [Prod. Release 1.29.26](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.26) - 2026-11-28

### 🧪 Testing

- [`fb3e659e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fb3e659e78f7ac2f86677f880901455b75cec21a) *(install)* Expect a bare split-package request to resolve as its default sub-package

### 🩹 Bug Fixes

- [`29dad51a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/29dad51aab314188439698b0baf67f80b77a534d) *(hooks)* Run PreTransaction hooks before uninstall and update, matched against the packages being removed or replaced; they were parsed but never run
- [`4c86402d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4c86402d28cd50311b4e0cf170840aa001e7a98e) *(bundle)* Count fetched files instead of listing each one, which flooded CI logs for vendored dependencies
- [`a5121ec2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a5121ec2df1399fb49ef0d2b0b9f39a6e55ecf63) *(lua)* Run cmd() commands with stdin from /dev/null, so a program reading stdin cannot swallow the end-of-command line and hang the build

## [Prod. Release 1.29.25](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.25) - 2026-11-28

### 🩹 Bug Fixes

- [`36a23c87`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/36a23c877d2aaa4bc4d601e2edc7c51ec4eb1af4) *(install)* Check cached archives quietly and report an earlier build in one line instead of a hash-failure report
- [`82b15245`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/82b15245d9e679bc0293a910e96e352214e13baa) *(install)* Resolve a bare split-package request as its default sub-package, so @core/zoi and @core/zoi:main are one package (both were installed and conflicted)

## [Prod. Release 1.29.24](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.24) - 2026-11-28

### 🛠️ Build

- [`a11695e1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a11695e1845c33af484073b4dc7d3c8cb5f1ea2e) *(release)* Sort the source tarball's generated files in the C locale, so local builds match CI

### 🩹 Bug Fixes

- [`679570c3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/679570c302dd7010d558c597aaa14b9224e75957) *(core)* Keep root's cache and state in /var/cache/zoi and /var/lib/zoi/state, never a home directory (sudo wrote root-owned files into the user's home)

## [Prod. Release 1.29.23](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.23) - 2026-11-28

### ♻️ Refactor

- [`37797f8b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37797f8bdeb9c247fd8a4b3afef1fe96337bdb47) *(telemetry)* Replace posthog-rs and sentry with small built-in clients (drops chrono entirely)
- [`6592ebc4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6592ebc4aa4151b355403f52562b805023b1464d) Replace chrono (unmaintained, RUSTSEC-2026-0543) with jiff

### ✨ Features

- [`4409fbdf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4409fbdfadf8498f5669f5efbfe1cc4d1a2f535f) *(scripts)* Check distros against os-release(5) and other freedesktop.org files, FHS 3.0 and POSIX.1-2024, with a C helper (just distro-check)
- [`065f340a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/065f340a61035e059858a11220f1e8a3d314a12a) *(scripts)* Add distro-check.sh, a POSIX/FHS completeness check for running systems and unbooted roots

### 🛠️ Build

- [`f51d7efc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f51d7efc4f02f67d8abd9620f1a7c307c0317942) Raise the minimum Rust version to 1.95 (spdx 0.13.7 needs it)
- [`f1696d04`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f1696d04f35cea3a79f62dde9f7ab2889a84e437) *(deps)* Build purl without smartstring (unmaintained, RUSTSEC-2026-0249)
- [`d38b414e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d38b414e69e390a3e4e7c85c7f7882fdaa72f591) *(release)* Make the source tarball's permissions independent of who builds it, so CI and local builds match

### 🩹 Bug Fixes

- [`1610b3bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1610b3bbc82f9631fbfb839c18ec4cb842e499d0) *(scripts)* Build distro-check's C helper inside the checked root, so its own C library answers (static builds measured the host's)
- [`f545bcae`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f545bcae3ec90c0da0955d29dcc207c3c333d658) *(core)* Mark the openssl dependency as used
- [`6601791a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6601791a90987cefe07961ca4e27dadb8253d1d5) *(telemetry)* Borrow the Sentry client when sending (clippy needless_pass_by_value)

## [Prod. Release 1.29.22](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.22) - 2026-11-27

### ✨ Features

- [`c900fa91`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c900fa9164fedd4440ba2a3bfb820f27382487b2) *(system)* Make secret hash produce yescrypt by default, with Argon2 behind --algorithm (logins cannot check Argon2)

### 🧪 Testing

- [`8b17cd0e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8b17cd0e8d7c0429e693114fe078dd61dd01b8be) *(system)* Keep rustfmt from rewrapping the networkd file string (format_strings split its \n escape)

### 🩹 Bug Fixes

- [`e90a1386`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e90a1386687f9cb8d89c4e86628feeff8403a447) *(daemon)* Ship the PackageKit D-Bus policy, fix zoid.service keys systemd ignored, show the full PackageKit error
- [`41e19ad4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/41e19ad4134f212ab07a3a681c8b950798f941cf) *(system)* Write the active-generation marker inside the target root, not on the build host
- [`4011b65b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4011b65bb1a12c560a47672b596d89f033c0d50a) *(core)* List Zoi itself as a package manager on ZoiOS, so zoi info shows it as native

## [Prod. Release 1.29.21](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.21) - 2026-11-27

### ⚡ Performance

- [`fd05021e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fd05021e8b38b2778c0390fb1c04cbdfc64d9272) *(sync)* Index each sub-package archive's file list and sizes, so conflict checks stay local
- [`07c7428c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/07c7428c43e72d94a319fd47c826c04c93d46a43) *(resolver)* Resolve and evaluate each package's recipe once per run
- [`6cb3ef1c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6cb3ef1c6e2afd652846ca8035af070edf630cf1) *(core)* Probe the host's kernel, CPU and GPU once per process
- [`bc92016c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bc92016c920dcacc6c029f5260d46cec9cd65498) *(sync)* Rewrite only changed packages in the index, and fetch registry keys at most weekly
- [`86f20cca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/86f20ccaac194f27f7548d767b5f1bda0f98d076) *(sync)* Reindex only recipes that changed, and stop fetching archive hashes during sync

### ✨ Features

- [`1042dd33`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1042dd3319058e31ac9bc64400139d6ebf8d93f5) *(package)* Let sub-packages declare their own bins and provides (sub_bins, sub_provides)

### 🛠️ Build

- [`582ef45e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/582ef45e67fac1d32f72b4d428b51b44ed5a7cfe) *(deps)* Build libgit2 into Zoi instead of linking the build host's
- [`9a5d15a9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9a5d15a9749cc95e50e5f1b722148f32629e3b64) Take the commit from git before ZOI_COMMIT_HASH

### 🩹 Bug Fixes

- [`26e4a885`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/26e4a8853197105e57afb5fe49776494daba207e) *(system)* Write a valid systemd-networkd file (a stray escape broke [DHCPv4])
- [`48d5c52f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/48d5c52f64f9fb8a6e7e485a64ea09535c115f12) *(install)* Install a sub-package of an installed package; quiet installed dependencies
- [`88323c80`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/88323c80b9e11b12ccde3d03cffc220331f4206f) *(system)* Give commands run in a target root the target's standard PATH
- [`1d932a55`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1d932a55280b1f3321d6ab25b82e73a09641dd7f) *(install)* Download an archive shared by two nodes once, not twice into the same file
- [`430fb76b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/430fb76b6fa03949fa6aef210a4cfc09bd463614) *(install)* Resume downloads only of an unchanged file (If-Range) and retry any checksum mismatch from scratch
- [`ec17bd82`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ec17bd8220588bdd0855a83393788a1912ecdf13) *(lua)* Name the file when IMPORT cannot read it
- [`1330e222`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1330e222e8742d5cb78af87269c06903b5a6b113) *(install)* Treat an HTTP error page as a failed fetch, not a checksum
- [`e0674fd9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e0674fd9e3ec371a07cc0a4d24bd247a6a166217) *(sync)* Do not give sub-packages the hash of the plain archive

## [Prod. Release 1.29.20](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.20) - 2026-11-27

### 🛠️ Build

- [`44b2b4f6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/44b2b4f672f65f31e37db27bf2a4adca1a062665) *(deps)* Update sevenz-rust2 to 0.27

### 🛡️ Dependencies

- [`f4c09e2f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f4c09e2fa314bc53637790c6aee5ee401c637f32) Update

### 🩹 Bug Fixes

- [`bc3b7e24`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bc3b7e24e5f5d55db94d26d96850c10b76f76d67) *(resolver)* Find a named registry synced in another database as root, and sync where release CI resolves

## [Prod. Release 1.29.19](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.29.19) - 2026-11-25

### 🩹 Bug Fixes

- [`9ed49658`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ed4965837716c0502a329065fef4cf800c01aa4) *(system)* Build the settings module on Windows (symlinks only on Unix)

## [Prod. Release 1.29.18](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.29.18) - 2026-11-25

### ✨ Features

- [`fb3b6774`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fb3b677498ae5458385cfb2c79392f33079a8259) *(system)* Apply installer settings from system.lua (time zone, locales, keyboard, networking, NTP, hostname)

### 🛡️ Dependencies

- [`92e90e8c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/92e90e8cc5a3cfbcd22f9c5bd52991ebaa4aedd7) Update

### 🩹 Bug Fixes

- [`27d11309`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/27d11309eef2e15b682ee98f348d5a512e652c57) *(resolver)* Keep reading requirements (^1.2.3, >=1.0.0) as ranges, not versions
- [`af54cbc8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af54cbc8a96ac7ba41be383fe68cb2322775027f) *(resolver)* Parse versions with letter suffixes or leading zeros (2026f, 10.6p2, 2.03.44)

## [Prod. Release 1.29.17](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.17) - 2026-11-23

### ✨ Features

- [`a1428575`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a142857523607ff6a6adcdd947a874a40ed7e29a) *(lua)* Give sub-packages their own license/doc directory and let zlicense/zdoc rename files
- [`33ebc0b9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/33ebc0b9b7511a035a29f400f22ff28c0e793727) *(tree)* Make --reverse walk the registry indexes, not just installed packages
- [`bf6a1479`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bf6a14796e1ccc6c86c3fc950031f26eb08c385d) *(tree)* Add --reverse to show what depends on a package
- [`2f50c31c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2f50c31c126bd79df4f25229b6697fb9a64cb1ad) *(lua)* Keep secret-looking environment variables away from package code
- [`7392cbf8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7392cbf88c23b9381d5d2328638aca305f5660e3) *(install)* Report a delta upgrade as one line naming the package, versions and checks

### 🛠️ Build

- [`7578b5bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7578b5bbfe837b05cc5d86b545930576c014bc16) Add just completions to generate shell completions from the release build
- [`7718d850`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7718d8508fd8d69989d9def4392dc918d419fad4) *(man)* Stamp man pages with the Zoi version and each page's last change date, rendered by one script

### 🛡️ Dependencies

- [`29beaa22`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/29beaa223004dcdc27151f8e3a1af0258fb4aa09) Update

### 🩹 Bug Fixes

- [`e48a87c1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e48a87c1329a5238129c79832ed9d766b0021fdd) *(lua)* Drop the os.getenv guard Luau never needed and fix its test
- [`c5a7e98c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c5a7e98c25a9d5430ebd5738ae80078c3e75c5dc) *(system)* Resolve names inside distro chroot with a copy of the host's resolv.conf
- [`8417c1b1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8417c1b1f6b406e3f3c596c688309d2516b163cc) *(resolver)* Fall back to the invoking user's synced registry when running as root
- [`7bb5ba62`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7bb5ba621ead3b0e56500608304797900e8a0c8d) *(uninstall)* Restore the version directory used after re-pointing latest
- [`3815347f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3815347f3c9b2dde41d7dcd36d47cfe8a44d8437) *(store)* Write latest and alternatives links that stay valid inside a root, and make a relative --root absolute
- [`23e08e37`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/23e08e37b3233eb5ba6f8fcc362459c717df5e5e) *(resolver)* Read registries from where zoi sync writes them as root and on a sysroot, and report packages update could not check

## [Prod. Release 1.29.16](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.16) - 2026-11-22

### 🩹 Bug Fixes

- [`99b9b275`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/99b9b2756f4e96df91c874b17869105e1e69b0a3) *(install)* Never package the info directory index, and run hooks from signature-verified packages without a trust prompt

## [Prod. Release 1.29.15](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.15) - 2026-11-21

### ♻️ Refactor

- [`cc1982e6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cc1982e6c784bcd13be29109624aa19c066db7fd) *(hash)* Record SHA-512 for every hash Zoi makes itself and keep reading SHA-256

### ✨ Features

- [`00ccf041`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/00ccf0413ffa661ec374528790c725a5c6dab774) *(lua)* Add check and env options to cmd, run commands that exit the shell once, and remove verify()

### 🛡️ Dependencies

- [`5b86f530`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5b86f530a3ca594c3cc9ec2bb4687d540e48f043) Update
- [`eac7b768`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eac7b7680a797e7da8f691ab772bd03f04c796d6) Update posthog-rs to v1.1.3

### 🩹 Bug Fixes

- [`4bc00ca5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4bc00ca5fbfa9baa615a65fcb5100d78be42aea0) *(package)* Keep setuid and sticky bits for system installs and never package shared-writable files

## [Prod. Release 1.29.14](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.14) - 2026-11-18

### ✨ Features

- [`931fc84b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/931fc84b0306ca77fa3e00afbb7a7a411a1a2048) *(cli)* Credit the author and contributors in zoi about
- [`5473802f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5473802f2ea93d7fcd6beebacc298b01e21a9472) *(install)* Show sub-packages and hook progress during installation
- [`3ec1a814`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3ec1a8142121c6c01682a92e680849c908cadcfb) *(cli)* Show and clear the system archive cache in zoi cache as root
- [`0819e573`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0819e57325d0658023580e9aeb53e42f075a0dfd) *(install)* Keep downloaded archives on the host when installing into a sysroot

### 💼 Other

- [`6b70d9bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6b70d9bba296140630b09513d44e845f168d328f) *(cli)* Fix clippy warning in cache list

### 🛠️ Build

- [`ffda4f00`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ffda4f00cd6ed4a38290aa9e4c9c8c9bffeb533a) Fix WITH_BIN builds of zoi-mini and zoid, and accept 'both' and space-separated options in configure
- [`d935298a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d935298a5dbf252ab876e257836d6c0e3dfa018e) Use kache, mold and system libraries to speed up builds

### 🛡️ Dependencies

- [`b3e6af1f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b3e6af1f8ebdfee8d359a4677556df1eec354acc) Update posthog-rs to v1
- [`53fcc6c1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/53fcc6c13e2b1e15a15994b37c15d7ff98127dbc) Remove unused dependencies reported by cargo
- [`ca8e94f6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ca8e94f6f68665f151114970d25d8bc638590600) Update cargo
- [`23508269`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/235082695451e3f0841a80597aece8ad5a1ebf37) Update nix flake

### 🩹 Bug Fixes

- [`6dc126d5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6dc126d55d745931663798e31a37297778a0cf37) *(tests)* Answer the stub PostHog server with v1 per-event capture results
- [`cce56a43`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cce56a43897d66bb70214cdb508b7490b4b1a945) *(tests)* Fail the retained-log rollback test with an uninstall that cannot be restored
- [`39fb804b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/39fb804bacad138ad55a3baede12f572b7eb4136) *(uninstall)* Remove a collection like any package so its other sub-packages and versions survive
- [`2a5e4487`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2a5e44871abe7911436eac7ba4262a623deeb4ca) *(install)* Refuse entries that collide through symlinked directories and find owners under the real path
- [`588ceea1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/588ceea19e48d6d5da923942977ad3817b717c5e) *(package)* Keep the original ELF when relocation produces a misaligned segment
- [`a8596d48`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a8596d48eaec1c6db3b0f0e2dbb44d2e545ab671) *(transaction)* Undo installs in reverse dependency order
- [`c7d062ba`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c7d062ba384044c4170cd271e2c190473d0bf105) *(transaction)* Roll back installs without dependent checks or collection cascades
- [`9a93a1bc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9a93a1bcbf86b0f5aba3be5f9c608ce63331f64e) *(package)* Only relocate package-store ELFs that load libraries, keeping existing RUNPATHs
- [`922b8f72`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/922b8f72c08bbece3d3fd22cc1128288d1357f69) *(cli)* Name the sub-package when an install fails
- [`6776b36c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6776b36cd6e541c3cc2306a7a959b901028a2cae) *(sandbox)* Skip the user namespace when running as root
- [`cb637160`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cb6371602278ca606655e868ac0af72336f03664) *(package)* Read string zchmod modes as octal and allow a /var/run symlink in sandboxed roots
- [`85d47413`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/85d47413ad2d8bd8ead86c96218957548838f0b2) *(install)* Replace stale cached archives and report what was verified
- [`9a8dc1e0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9a8dc1e027ec5cb06230a1783d3f8a066b5cbea0) *(ci)* Keep libgit2 vendored in CI and ignore the chrono advisory
- [`76d9f2ad`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/76d9f2ad1dd37cc5e8e73a34b1e68fade5b830fc) *(cli)* Exit 0 when zoi is run without arguments
- [`03c8b637`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/03c8b637dbf5d6b062a277adb1c218efb660a829) *(install)* Pause progress bars while reporting file conflicts
- [`38636c40`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/38636c400145a89711fa96e8e4a70e389fc11cbc) *(hooks)* Run package hooks inside the sysroot instead of on the host
- [`06525ea5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/06525ea51241f604fd9f4add2e8c65c5e9034225) *(install)* Keep '+' in cached archive names and make the fallback unique
- [`4f1d04c6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4f1d04c6c9f03d9f68ab05c6bfb1d591e1f8f036) *(system)* Install builtin PGP keys into distro build targets
- [`be389831`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/be38983144cf1c5bffef2acf7d6c40ee20e589ba) *(install)* Size sub-packages by their own archive in the install plan
- [`719b324e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/719b324e88cbe4ffac03d4af43aa88a0d2d4fe96) *(system)* Write a valid os-release marker that doesn't collide with packages
- [`579a0a66`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/579a0a661cc091a13f35e42682761e4f4c79063f) *(system)* Bootstrap distro build targets from the host's synced registries
- [`a95bde23`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a95bde238685efe6864309c69175e85606f908db) *(install)* Resolve snapshot versions and main_subs dependencies

## [Prod. Release 1.29.13](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.13) - 2026-11-13

### 🔀 Merge Requests

- Fix(security): Close pre-release trust gaps and state bugs before v1.30.0 [!136](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/136) by @zillowez
- Feat(cli): Harden --pure builds against host dependencies [!130](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/130) by @zillowez

### ✨ Features

- [`0d599a5d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d599a5d5646aeea2fb220c48c8110fc6a51ff37) *(package)* Strip ELF files at build time with optional debug sub-package
- [`c0eddcea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c0eddcea76adb0f854422d9e505d518bca7ae781) *(cli)* Point Zoi-managed installs from zoi upgrade to zoi update
- [`c842c16f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c842c16f1c2c99681f7ff91c313db78346612735) *(cli)* Harden --pure builds against host dependencies

### 💼 Other

- [`6277a515`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6277a515a26f2ed7d0ff7802e03c0d8484aa6049) *(changelog)* List merge requests first in each release
- [`1f8488a3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1f8488a3ef47362dd7b8684f619308e0ef5dfea8) *(changelog)* Show merge requests and issue links in git-cliff output
- [`b5fe0061`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b5fe00611e3f09a00ea498294d6bbfc15976b1c1) *(package)* Fix clippy warnings in strip and build
- [`de6fd799`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/de6fd7997ef6897968b070d081b00b58fa9dbb1b) *(tests)* Rename regression test files by topic

### 🛡️ Dependencies

- [`137f413c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/137f413cd9b7704cc6a6095748877aa71f022e9c) Allow BSD-2-Clause for zstd-sys
- [`1fba1602`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1fba1602bd519bea2d1eeb355a4cc45885229bc8) Update deps

### 🧪 Testing

- [`d959db20`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d959db206720624f7ebb8ec6aa6639027b1bb555) *(package)* Cover staging roots being left out of pooled mappings

### 🩹 Bug Fixes

- [`e9d111f5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e9d111f543d09324a9cea7ab981fbb7aed81373f) *(package)* Ignore allocated debug-named sections when detecting debug info
- [`42b53619`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/42b53619f227ddcc42c2627216825e03de998ec7) *(install)* Pick the requested sub-package's archive after a source build
- [`b85df5f7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b85df5f7b0517a1fac2105bfcfcf61cfdbad6190) *(tests)* Match the shim's installed-manifest error in tool-versions tests
- [`996eb3ea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/996eb3ea0590a895e640a728934371ea783dd020) *(security)* Close pre-release trust gaps and state bugs before v1.30.0
- [`7edbc713`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7edbc7131e4e1f11612491f715b00cae57ac5007) *(package)* Ignore top-level staging directories in file pooling and building

## [Prod. Release 1.29.12](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.12) - 2026-11-07

### ✨ Features

- [`4f8cd582`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4f8cd582f8985350055f0ef3208ffa4eda562c46) *(package)* Support independent per-subpackage .zpa archives and deltas

### 🛡️ Dependencies

- [`098e6de2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/098e6de2d0489af67550b0ef6cf8d3ffb95a9b8c) Update cargo

## [Prod. Release 1.29.11](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.11) - 2026-11-07

### ✨ Features

- [`ec6e9376`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ec6e93768bf7ba4fbbb80011df34fa01531d5643) *(package)* Add flexible quiet configuration options for lifecycle stages

## [Prod. Release 1.29.10](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.10) - 2026-11-06

### ✨ Features

- [`3bec9922`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3bec9922a9357f13803ab1910946c7ecf3947155) *(cli)* Improve file ownership querying and command output handling

## [Prod. Release 1.29.9](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.9) - 2026-11-05

### ✨ Features

- [`c440e83c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c440e83c79981b0f41da94d882b4f5977438b3e3) *(core)* Preserve file modification times and improve shell session error handling

## [Prod. Release 1.29.8](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.8) - 2026-11-04

### 🩹 Bug Fixes

- [`c8e56132`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c8e5613267ac4602a2885fc0fc38e43561c50824) *(package)* Include sibling asset files and subdirectories in bundle

## [Prod. Release 1.29.6](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.6) - 2026-11-04

### ✨ Features

- [`0bdf000c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0bdf000ca37f44a32a14b9574bee4d43df400601) *(package)* Support symlinks when bundling package assets

## [Prod. Release 1.29.5](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.5) - 2026-11-03

### ✨ Features

- [`fa0b755f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fa0b755f7b5c1df188a0df9be9caa93ffeba566a) *(cli)* Add custom categorized help template and move migrate to package subcommand
- [`726b02af`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/726b02afa9446e31a910441bb48c8551be65615a) *(package)* Add support for disabling ZSA source archiving

### 🛠️ Build

- [`fa9f55ca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fa9f55ca154e2595bba303f46171b60487792bd6) Fix Justfile clean command

### 🛡️ Dependencies

- [`375e0423`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/375e04231f69a8f8377c59d833cf8d51732d48d1) Update cargo
- [`1cd6bafa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1cd6bafa39690fd17736fd76db8835c7c7705b54) Update nix flake

## [Prod. Release 1.29.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.4) - 2026-11-02

### ✨ Features

- [`af144973`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af144973bace8eff546412353da93c93aa61c9ff) *(install)* Add availability check for native dependencies and support NixOS
- [`0ad2799b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0ad2799b686fb9a6bf446d076bec37bb6b0ecf88) *(packaging)* Add support for OpenSUSE Build Service (OBS)
- [`ad91791a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ad91791a9c228efae6a157f12af091b4564c705e) *(package)* Warn on obsolete delta keys in registry manifests and improve transfer stats

### 🛠️ Build

- [`7a39d59a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7a39d59a707a6546898244dd88da43d9d1103137) Update justfile for nix
- [`8297ac97`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8297ac97e394a1addabf25587d59ef92658a14c8) Add Nix flake

### 🛡️ Dependencies

- [`6e2b0b5b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6e2b0b5b9cb3385d0837f0c82a03e8bf195e86f3) Update nix flake
- [`49cfecb2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/49cfecb2f3a3b36194ee2281bf4d78ee103dd4f2) Update

### 🩹 Bug Fixes

- [`29aba251`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/29aba25127933bafaeb508ee8fc1f81e7fd8ab49) *(lua)* Include captured stderr in unexpected shell session termination error
- [`86eac95f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/86eac95f058b70b9a53fcfc14bea4f49ef83bfbe) *(deps)* Downgrade luau0-src to 0.22.0+luau740

## [Prod. Release 1.29.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.3) - 2026-10-18

### ♻️ Refactor

- [`9b1b87b8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9b1b87b8d5352f030e50f4fe63fea36db9d795f7) *(daemon)* Upgrade to zbus 6 and update connection handling

### 🛡️ Dependencies

- [`c65421a0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c65421a04dff9de68f8db96ae92d2d00727453ff) Update

## [Prod. Release 1.29.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.2) - 2026-10-17

### ♻️ Refactor

- [`da8f22af`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/da8f22af58cba03c8679381886236a039ddcc005) *(registry)* Replace .zdelta snapshots with zsync incremental transfers
- [`c45cde81`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c45cde8159b86aa469ae3290098e682095215a6f) *(core)* Introduce dedicated zoidelta format and type constants

### 🩹 Bug Fixes

- [`4fc30cb3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4fc30cb361749a8dae0e3bc9e8e5d4a84e7762c3) *(sync)* Exclude .zrepo sidecars from snapshots

## [Prod. Release 1.29.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.29.0) - 2026-10-16

### 🔀 Merge Requests

- Deps: Update Rust crate toml to 1.1.7 [!96](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/96)

### ♻️ Refactor

- [`0c34c408`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0c34c4087aa3438119e0cb3cbbcb7fde33e3a49b) *(cli)* Remove zoi use command and integrate pin/unpin config sync
- [`ac9bc13c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ac9bc13c339335920c0f46976dc48139b0e152fd) *(ci)* Pre-render and publish man pages as release assets
- [`f13c0b44`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f13c0b4455a3d2933cd686ff1536db856557796b) *(version)* Integrate zfvm crate for version parsing and projection
- [`e4479ebc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e4479ebcc6d045f330217be2662e7d760da08371) *(utils)* Enhance security with robust path validation and safe file operations

### ✨ Features

- [`36483298`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/364832980659468294bae48592811225acaf8ec7) *(project)* Support single-line package blocks with keyed entries and add frozen install mode
- [`57b85f9b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/57b85f9b623326d8b55e34d6416f45ed66e29b0a) *(cli)* Add zoi init command and improve project scope handling
- [`b844da7f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b844da7fb3b6b41966e9ef564fca905c931e2efb) *(project)* Support keyed package entries and enforce project scope for --save
- [`4ff40d33`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4ff40d333762a60fdd08534adeef9c19ae8f047f) *(lua)* Support bare PGP key fingerprints in addPgpKey
- [`1a910cc4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1a910cc487b680fbe76f34294ceaad6ce679ed26) *(zoios)* Add accounts, kernel pipeline, bootloaders and alternatives
- [`5473cf97`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5473cf975eac82071ca6895dc7d678ba95e238f4) *(sync)* Add .zrepo snapshot and .zdelta incremental update transport
- [`4571aadc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4571aadc9822f4b66116c5de2f6fc00ae0a63858) *(project)* Add support for repository imports and package exports

### 🔒 Security

- [`222e460b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/222e460bb0d9104cf77b09124260bccbabcc777d) *(core)* Implement strict path safety and input validation checks

### 🛡️ Dependencies

- [`b858b647`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b858b647a6e93426a4fe32090bff45cfc6761e07) Update zbsdiff to v1.6.6
- [`fd7228e1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fd7228e1252911535c05bbea059fd721c2db7bab) Update
- [`52a504ee`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/52a504eeabc573a65e7450844574adbe58b83665) Update sha2 to 0.11.1
- [`6b1ad063`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6b1ad0636b7fba459411d97ae3755bfc2ecb9f91) Update Rust crate toml to 1.1.7
- [`ad42f416`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ad42f416580986b4adb9730324c09cc1e85bc1be) Update deps

### 🩹 Bug Fixes

- [`06f58bc9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/06f58bc9d4137fc7ed80327d7d661cda13ba3ebd) *(install)* Enforce package file ownership at install time

## [Prod. Release 1.28.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.28.0) - 2026-09-17

### 🔀 Merge Requests

- Feat(telemetry): Integrate Sentry for error tracking and local crash reports [!84](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/84) by @zillowez
- Deps: Update Rust crate uuid to 1.26.1 [!81](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/81)
- Deps: Update Rust crate toml to 1.1.6 [!80](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/80)

### ♻️ Refactor

- [`08a2cbca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/08a2cbca8ab9f4ded6df3d6cc3ed1e9cbcf99ea9) *(telemetry)* Reduce telemetry timeout and flush durations
- [`a9cc0634`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a9cc063481963d066257719a0e3967e43c690958) *(telemetry)* Replace command events with dedicated DAU ping

### ✨ Features

- [`289b8fa1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/289b8fa19feda37cbadaf28bb28c38a867d57091) *(telemetry)* Implement durable out-of-process PostHog delivery queue
- [`2be2dd96`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2be2dd96a9811fd6f8cfbffb77a5b69f883baa1e) *(telemetry)* Throttle command events to once per day
- [`06f904cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/06f904cc42f89a761805c928625c21b8870ca8e1) *(telemetry)* Integrate Sentry for error tracking and local crash reports
- [`ecc95105`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ecc95105ff827a168bb6f3da976d31d628938681) *(uninstall)* Support version-pinned uninstalls and automatic rollbacks

### ➡️ Migrations

- [`c16857d2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c16857d274a856494ac9f99962095cc3b5d94c00) Migrate install manifests from YAML to JSON

### 🛡️ Dependencies

- [`f2cf16b8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f2cf16b8accc682341e73e143753a5f1892acfbc) Update posthog-rs
- [`531b9072`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/531b90727d69ab8502852c8372846e8c713e951d) Update zbsdiff to v1.6.3
- [`304aa552`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/304aa55277fcf5be132900445c62234ddc9f928d) Update
- [`3d7411b2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3d7411b20c6da925045ac598d1e5b6caf73a572b) Update Rust crate uuid to 1.26.1
- [`4c7594b3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4c7594b30e0e50aaa16694e3d1eca8d3b2ea7fcf) Update Rust crate toml to 1.1.6

### 🧹 Cleanup

- [`94698697`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/94698697f461e34bd2e386140991c9fac8fd09e7) Remove zoi.yaml support completely

### 🩹 Bug Fixes

- [`50d8373c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/50d8373c27343c9fd356e01fa925470266bd2bc9) Improve install message and hint handling for deps-only flag
- [`a1cde51e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a1cde51e7098d4fff428c05cc8923ed7e6743ecb) *(install)* Fix silent no-op for --deps-only and install external dependencies
- [`5f9aaabd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5f9aaabdbf08d57b32f8f41a29de0de62ff26a4e) *(db)* Implement null-safe package upsert and schema healing
- [`cce2f8b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cce2f8b7b77bd63e633dd22873a1e960f6278828) *(hooks)* Trigger post-transaction hooks during installation and fix placeholder matching

## [Prod. Release 1.27.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.27.2) - 2026-09-10

### 🔀 Merge Requests

- Deps: Update Rust crate reqwest to 0.13.5 [!79](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/79)
- Deps: Update Rust crate zstd to 0.14.0 [!77](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/77)
- Deps: Update Rust crate dirs to v7 [!78](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/78)

### ♻️ Refactor

- [`b88ebe3c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b88ebe3cba45ddf2067eeada899c3de016d16492) *(cli)* Aggregate package update outcomes and summaries

### ✨ Features

- [`9f55067b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9f55067bf25c876b18035a08f732b618784aa225) *(install)* Add force re-download support to discard cached archives

### 🛡️ Dependencies

- [`fd9b709e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fd9b709eab15ad312dfd38e9157bb78520929870) Update zbsdiff to v1.6.2
- [`42de405b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/42de405b4ea8778eeb98d3c95ce8e2e981a22eaa) Update zbsdiff to v1.6.1
- [`b5d5701e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b5d5701e355a6cf96b2f5c20c37fc9578a13660f) Update Rust crate reqwest to 0.13.5
- [`a3945f04`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a3945f04f25c8e52e1c5e9ea61e67cb7360f211f) Update Rust crate zstd to 0.14.0
- [`2e5cacd4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2e5cacd459fe5181c730df98793bb7fc792d5dbc) Update Rust crate dirs to v7

## [Prod. Release 1.27.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.27.1) - 2026-09-05

### ♻️ Refactor

- [`58b74538`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/58b7453850dd872c374a1d7ba04e743348b0f539) *(cli)* Replace custom TUI manual viewer with system man/info viewer

## [Prod. Release 1.27.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.27.0) - 2026-09-05

### ♻️ Refactor

- [`ff64beba`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ff64bebab5256550140c1e25dd901fc2bdafe269) *(core)* Migrate delta module to use zbsdiff library
- [`08740b5f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/08740b5fe5ab114587e5de8f713847b99cd6b554) *(deps)* Replace self_update and sevenz-rust with alternatives
- [`16d79d8c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/16d79d8cbe9c539d2a323239fe86c42ef7c63598) *(docs)* Migrate man page generation to AsciiDoc and asciidoctor

### ✨ Features

- [`e3441cd5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e3441cd51e849b86e1fd4e389d28502ded6a4f43) *(purl)* Support list-form build dependencies and local DB resolution
- [`c1601488`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c160148875d0dbdc650afd0446140108b88ff5ba) Support sequential multi-step delta package upgrades
- [`8e88341c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8e88341ce6fb907e43f7ae5db8194ef585ba483d) *(core)* Implement embedded built-in registries and handle resolution
- [`45f50550`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/45f505503d0920367ab1e8c9898ccd869baa9a76) *(lua)* Support external license URLs in license validation
- [`16f5aaea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/16f5aaea72afcc7619fea62001080fca52bbd980) Add package verification, embedded signatures, delta upgrades, and transaction undo

### 🔀 Merge Requests

- [`7e7839c2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7e7839c275081c44e07a0c01f7322e1b7057659e) Branch 'new-release' into 'main' [!68](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/68)

### 🛡️ Dependencies

- [`601ad612`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/601ad612c97708dcef88368771cf1f7b68593378) Update
- [`5ddf3fe5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5ddf3fe5d3d122290cc0ed9477eca6f143d7e688) Upgrade argon2 dependency to version 0.6.0

### 🩹 Bug Fixes

- [`fead7502`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fead75026a76bb2eb5a360830748b79fb1f0feb5) Preserve built-in trust authorities when selecting the official registry via handle
- [`956757da`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/956757da8c451ed5cb00a690f349a5086b591a09) *(resolver, pkg)* Improve package management, resolution, and policy compliance
- [`81a3fd1e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/81a3fd1e2d1a78ffcef31879f9a6cf443e3d2bf9) Correct semver parsing for version requirements

## [Prod. Release 1.26.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.26.1) - 2026-08-26

### ♻️ Refactor

- [`af9c3cca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/af9c3ccac3eca55a0f7a45ca0e26817627fc1062) Update binary installation paths to use standard local bin directories
- [`69e7040e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/69e7040ef8d2fd449d7a05a85146ebd7badd1c57) *(cli)* Consolidate clean command into cache clear

### 🩹 Bug Fixes

- [`1f3472f0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1f3472f0981b8c00f739706bd8b5fb2292f07369) *(package)* Relocate ELFs before pooling to ensure manifest consistency

## [Prod. Release 1.26.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.26.0) - 2026-08-25

### ♻️ Refactor

- [`b3512413`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b3512413a802b82409814a96538ef3efef3ad474) Enhance packaging security, service management, and directory copying

### 🔀 Merge Requests

- [`cbf12732`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cbf127329177ffc85a037dccb685d5b0c87e3d65) Branch 'minor-release' into 'main' [!67](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/67)

## [Prod. Release 1.25.5](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.25.5) - 2026-08-22

### 🔀 Merge Requests

- [`a04d45c0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a04d45c09a406c13ac5dd29be8354cd47d4f58b5) Branch 'fix-zoi' into 'main' [!64](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/64)

### 🛡️ Dependencies

- [`773e738c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/773e738c5dd8ce1ffeaa01f4f7e834cfc9b4f57b) Update zbsdiff to v1.5.3

## [Prod. Release 1.25.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.25.2) - 2026-08-16

### 🛠️ Build

- [`ca56aa18`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ca56aa18125fc88dcf112ef872d7e0b1ae65d3ef) Fix COPR RPM spec

## [Prod. Release 1.25.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.25.0) - 2026-08-15

### ♻️ Refactor

- [`acbea5f8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/acbea5f899f9af5011205d4fa505cf61b528a8aa) *(core)* Migrate from bsdiff to zbsdiff for delta upgrades

### ✨ Features

- [`2d6eb52e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2d6eb52e4bdab68fa30ac44ba5e1e9f1b2006274) *(system)* Add generation pinning and ZoiSEC key export/import
- [`dd0a3128`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dd0a31283fd853424bcd60659d38647c4d94018d) *(license)* Implement SPDX expression evaluation for license policies
- [`d430c0fc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d430c0fcd8d5e2a21755a2b4e099afbb8f941066) *(core)* Implement ZoiOS-only package constraints

### 🔀 Merge Requests

- [`13a1f035`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/13a1f03529506a7ba8575e4a3011ee45086d429d) Branch 'renovate/clap_mangen-0.x' into 'main' [!61](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/61)
- [`8311032f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8311032f77c9013d53a9f675ce4f94fab2c0d91b) Branch 'renovate/serde_yaml-0.x' into 'main' [!60](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/60)
- [`67804c1d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67804c1dbcfb09e6271cd9dee30285cefec9a385) Branch 'renovate/comfy-table-8.x' into 'main' [!54](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/54)
- [`15d4b5ac`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/15d4b5ac5c00d1b71b0a4d069e33bfcc808e97e8) Branch 'renovate/spdx-0.x' into 'main' [!57](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/57)
- [`ce1b2dfd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ce1b2dfddbdc20d6c4660319c85b51cb8fb9b4e0) Branch 'renovate/thiserror-2.x' into 'main' [!59](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/59)
- [`27a3ec28`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/27a3ec289e228ed6f846e1353e70664a5104f161) Branch 'renovate/rusqlite-0.x' into 'main' [!58](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/58)
- [`914ec818`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/914ec81875ecd3c8ade503d9a1be787395362036) Branch 'renovate/ignore-0.x' into 'main' [!51](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/51)
- [`c9f57849`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c9f57849f7a90f7e346f7116615f069db4292f33) Branch 'renovate/clap-4.x' into 'main' [!55](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/55)
- [`17593df9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/17593df9ba473bdd18c72b1d7c1a75a024999dc2) Branch 'renovate/base64-0.x' into 'main' [!52](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/52)

### 🔧 Configuration

- [`a18dc5e9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a18dc5e9ea11bbb3045e4720cec1936162fdee21) *(gct)* Upgrade Gemini model version in configuration
- [`3d9b9e95`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3d9b9e95f8369664e496029eccc1916972fbd43d) Update .editorconfig file
- [`f80c0164`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f80c016403302ee7996e8ee66c635e23f8a579f4) Add .editorconfig file

### 🛠️ Build

- [`fcb66526`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fcb66526de7914b9547c3cb62dc04533a980cdff) Update zoi.lua

### 🛡️ Dependencies

- [`adf9dac4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/adf9dac420e9a085ee2f8c7ced7aa4dffdd7fdd3) Update
- [`91d5d200`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/91d5d2001baabd7185305cd1795bcba53d480c93) Update Rust crate clap_mangen to 0.3.3
- [`24bdb341`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/24bdb34170dcea8b7a74449b699acffd18519047) Update Rust crate serde_yaml to 0.10.6
- [`4455e77a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4455e77a70793eba570737d472627595d09798d0) Update code to comfy_table v8
- [`fc73a0e2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fc73a0e2d8b7191c3e6b1557678b2dc55e2e4869) Update Rust crate clap_complete to 4.6.9
- [`7a7e1e8d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7a7e1e8da337519d0231e742dfa4241a52fbb76e) Update Rust crate comfy-table to v8
- [`7c9db58b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7c9db58b1817339baf9d268739bd1f68cc59237a) Update Rust crate spdx to 0.13.5
- [`00863f0f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/00863f0fabc6664547e3d79fac97e96978da40e6) Update Rust crate thiserror to 2.0.20
- [`9ebae7be`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ebae7be13255d3a698deadb04131529b7abb121) Update Rust crate rusqlite to 0.40.2
- [`9ba40801`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ba40801d085d1acc79d1a24717d7651e73d4e35) Update Rust crate ignore to 0.4.33
- [`2e10a3cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2e10a3cc3a6306c14c14f1c2691c98c2642e43eb) Update Rust crate clap_mangen to 0.3.2
- [`143550df`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/143550df41c884b34d49f730da4295b3be3c02ee) Update Rust crate clap to 4.6.6
- [`dc7de0a4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dc7de0a4214c4919fd7bc38905a7f1daadb53f0a) Update Rust crate base64 to 0.23.1

### 🧹 Cleanup

- [`8b356718`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8b356718b696417c8c3a1c4d4c30fac6218c3dd5) Remove NPM Zoi installer completely

## [Prod. Release 1.24.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.24.3) - 2026-08-01

### 🛡️ Dependencies

- [`e6e3aeeb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e6e3aeebe846b5e40da97ce5d41a762e9f447d5e) Update

## [Prod. Release 1.24.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.24.1) - 2026-08-01

### ✨ Features

- [`c3c98127`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c3c98127e71756aad7f85417039f13af6dba7e13) *(zoios)* Add support for package options and optionals
- [`52bf8552`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/52bf85525a94f9ff21bacd1881e0ff846995648a) *(core)* Add support for doas as privilege escalator
- [`8ba65e63`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ba65e63a32e8cde1f68ce72d3a019d156f7d001) *(lua)* Add init system detection to system environment

### 🔀 Merge Requests

- [`113b0c51`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/113b0c51b381055bd97e3de050162e0da2c1928d) Branch 'renovate/clap-4.x' into 'main' [!50](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/50)
- [`aface922`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aface922fe071453d5369ee51124fcfe5d9ea67b) Branch 'renovate/toml-1.x' into 'main' [!49](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/49)

### 🛡️ Dependencies

- [`75131a87`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/75131a87b3f369d9f2dd18be89fa98707904b9bb) Update Rust crate clap to 4.6.5
- [`bfd7f4dd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bfd7f4dd1d3a1ff3b27097f4139d4818c24de235) Update Rust crate toml to 1.1.4

### 🩹 Bug Fixes

- [`5636ed73`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5636ed73940e4a16fbba7367a780415fa7b58276) *(upgrade)* Handle release and stable tag formats

## [Prod. Release 1.24.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.24.0) - 2026-07-30

### ♻️ Refactor

- [`5ea382c3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5ea382c373a310caf893cc77bd74ecd95a9ce5ee) *(system)* Improve cross-platform compilation support
- [`8e52cf84`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8e52cf8475c2ee0800842a7c0e3d01b9862a1b07) *(core)* Update git source identifier syntax

### ✨ Features

- [`730e92ac`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/730e92ac7da017adfabd1c805c9554259f63a52e) *(pkg)* Replace remote manual spec with zman helper
- [`87477398`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8747739831b406df2d84fe8d2400c6a2ab3414ca) *(lua)* Add UTILS.DOWNLOAD utility with hash verification
- [`94b8cddf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/94b8cddf37432a5af95d9e35b5c36de5e8a08221) *(api)* Implement persistent shell sessions for cmd()
- [`fae911c5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fae911c5e3a04c1451e81b98238f7fe6dbf89a22) Implement package epochs and test dependency support
- [`964a74ba`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/964a74ba172208f679731b987593af24e9e40a7f) *(lua)* Support .zpa and .zsa archive formats
- [`65eec4b2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/65eec4b2dcb3a2d1f926922799972ad17bf10581) *(package)* Add pure build mode with isolated sysroot
- [`06598001`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/065980015f1fbc8c01ca8a7cb78165a9fc788d84) *(system)* Implement bootstrap diagnostics and improve chroot isolation
- [`438605f8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/438605f8e101176d63915577cf3454e29cc55e7b) *(pkg)* Improve backup file handling and add progress tracking
- [`a6e52fa3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a6e52fa35f5ff6947221ad3d6050978b90a7e73c) *(daemon)* Integrate zoid daemon into build and packaging
- [`d572d707`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d572d70770e6414a449cec59328a592413b6558a) *(sandbox)* Implement sysroot execution via bubblewrap
- [`ac0130e3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ac0130e3de5f74d32e0020c1f11d76e7b9c9835d) *(system)* Transition to transaction-based OS management

### 🏗️ Structure

- [`cb8ae4d0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cb8ae4d016724014965ffad9592082f4a2842b8d) Reorganize core path and home directory logic

### 🔀 Merge Requests

- [`bb839fc9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bb839fc96ccfea60890bb4490f9093565d713ed9) Branch 'renovate/clap_complete-4.x' into 'main' [!48](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/48)
- [`369f42a6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/369f42a6c4698297973c59638773449a771e113a) Branch 'renovate/base64-0.x' into 'main' [!47](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/47)
- [`67a1c2c7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67a1c2c7c7b3b9e28377e5d755acc37da46c1f42) Branch 'renovate/serde-monorepo' into 'main' [!40](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/40)
- [`1bdca07a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1bdca07a24bd44d91583c530a5cafd8a9e4dc203) Branch 'renovate/diffy-0.x' into 'main' [!39](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/39)
- [`44c739f7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/44c739f7a363c666c67c23030951dd18396c99d8) Branch 'renovate/clap-4.x' into 'main' [!46](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/46)
- [`1cc887ab`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1cc887ab0c5d032051c5e9bcffcd0923ad2b428d) Branch 'renovate/anyhow-1.x' into 'main' [!37](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/37)
- [`85f68454`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/85f6845486796ef03839c88057202d33a9c3cea3) Branch 'renovate/ignore-0.x' into 'main' [!42](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/42)
- [`bb9d14d8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bb9d14d8f153218c48444a14c1bf947e6fcf2ea3) Branch 'renovate/glob-0.x' into 'main' [!43](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/43)
- [`994379b9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/994379b90a825a0e73381df292478db6503b872d) Branch 'renovate/serde_json-1.x' into 'main' [!44](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/44)
- [`40f8bb1f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/40f8bb1f04cd4e94b2860d86e4be730033a1f8e3) Branch 'renovate/thiserror-2.x' into 'main' [!45](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/45)

### 🔧 Configuration

- [`f5bfd151`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f5bfd1519e81fcdcd1854b5190bc4fbe5450ca7f) *(build)* Add shebang to Justfile

### 🛡️ Dependencies

- [`6815c780`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6815c78087eee1d4e5cd4d0d685acfa58390532d) Update Rust crate clap_complete to 4.6.8
- [`7cb82f5a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7cb82f5a5cd3098bec3bfa678be760583c68a04f) Update Rust crate base64 to 0.23.0
- [`fffbd06d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fffbd06d63134328bfdd5b52c0759fefba81e6a6) Update Rust crate serde to 1.0.229
- [`78b9913a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/78b9913a6748031773d54b15c73959ded2d05ef6) Update Rust crate diffy to 0.5.1
- [`023d18e8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/023d18e87d318c8e9007f31cb9d1e0581c8ba38c) Update Rust crate clap to 4.6.4
- [`2905ebe7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2905ebe716f68978470f3bb86a159b9d2cae61df) Update Rust crate thiserror to 2.0.19
- [`50af1e38`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/50af1e38419f9bc3fd8738a27cdd54515d8489bb) Update Rust crate serde_json to 1.0.151
- [`1db79c44`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1db79c445d63a7cae6e8034965ba056511ce9abb) Update Rust crate glob to 0.3.4
- [`3ccdcefb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3ccdcefbb6b1cacebf721eba51047589fbf2eec1) Update Rust crate ignore to 0.4.31
- [`dfcfe887`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dfcfe887ea2ca42245229b14b17ad7fa353dd82e) Update Rust crate clap to 4.6.3
- [`160566bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/160566bb9636d409156f6fa9cd3dabd2e4fd543f) Update Rust crate anyhow to 1.0.104

### 🧹 Cleanup

- [`cb90355c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cb90355c67937a8570f803964bc2d5faf630ce2a) *(distro)* Simplify system diagnostics and improve error reporting

### 🩹 Bug Fixes

- [`e55d5218`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e55d52182ced89d2f5f2dbbcdd5dbc0a24002c4d) *(package)* Correct scoping of unix-specific path operations
- [`a4e076cb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a4e076cb319fe6433eb2fdd25f282391d8555173) *(zoiignore)* Implement recursive directory ignoring during bundle
- [`6155e192`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6155e19207f72407389aa321f33ac33c223c8824) *(config)* Change default build binary to zoi

## [Prod. Release 1.23.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.23.0) - 2026-07-19

### ♻️ Refactor

- [`e6a0a946`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e6a0a946ca92e614235d3bd95ed08cacb041bd8c) *(system)* Strengthen security and messaging protocols
- [`491bd54c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/491bd54cad5061ac16e6741b6834a2c2769358f7) *(cli)* Rename frozen-lock and frozen-lockfile flags to frozen

### ✨ Features

- [`f1c0596c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f1c0596c36ad4abfc922f2a353c11d3c07969235) *(hooks)* Add support for scanning bundled package hooks
- [`69c81b12`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/69c81b12077a6d584ea024c213039a832b407be1) *(service)* Add service enable and disable functionality
- [`40afed0a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/40afed0a1efcf79a6d8ac3c745ea6aaffb287d9e) Implement ZoiOS system and home management
- [`cb86bfcb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cb86bfcba458c5d2cde9a76cc06f5202b2d3b0e0) *(bundle)* Implement .zoiignore support and pre-bundled source detection
- [`372808ab`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/372808ab7b952438cc7ae7da743c0918eec1e81d) *(pkg)* Implement 3-way merge for configuration files
- [`eb62c434`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eb62c434671c0925d0bc2a77ac69f3e47b9c2088) *(cli)* Add download command and PGP signing for bundles
- [`15f9f64f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/15f9f64fb7fa1373f380917f780d885dac4531ba) Introduce zpa package format and zsa source bundles
- [`d0109706`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d01097060d39a4102eb819e9c8adebe9d3dfff62) *(package)* Implement ELF relocation engine and improve scope resolution
- [`471373db`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/471373db9d44606c3cf6e08b5c34c56b18aea8ed) *(package)* Implement hermetic build-time sandboxing
- [`4cfc8eab`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4cfc8eab0de4e5c4904e26cb83ac994673723784) *(install)* Implement context-aware default scoping
- [`85adcfd1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/85adcfd134b6054df7776498cc7290172ecac55f) *(upgrade)* Implement delta upgrades via bsdiff
- [`bc31fdd9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bc31fdd9a0fb8ccfc6af9b5be0068681eef4af5d) *(core)* Implement explicit installation scope control

### 🔀 Merge Requests

- [`097d1348`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/097d13487eddc4b1d5b11d9319b0f3f1360b3da9) Branch 'distro-builder' into 'main' [!38](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/38)
- [`bf686843`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bf68684300e056647af92a6d5cb0038b0295612d) Branch 'renovate/uuid-1.x' into 'main' [!33](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/33)
- [`675bb97c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/675bb97c57f42af857fcc397540ea3941154cdb6) Branch 'renovate/toml-1.x' into 'main' [!34](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/34)
- [`88e8c332`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/88e8c3323ee8215425f51b8899dbda60544f4acd) Branch 'renovate/regex-1.x' into 'main' [!36](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/36)
- [`cd6c75cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cd6c75cceffbd8ccd406d5496c993f8cb0df6820) Branch 'renovate/clap-4.x' into 'main' [!35](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/35)

### 🛠️ Build

- [`b6e4fc75`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b6e4fc75aa914ca3133eef00ede654da3189a332) Fix rpm spec
- [`276e67d2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/276e67d21a26e7731324ab212fc93031fe3eea2c) Remove incremental build number tracking

### 🛡️ Dependencies

- [`cfa74453`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cfa744532d14e519d65f9509156ca39100ebdf23) Update Rust crate uuid to 1.24.0
- [`a8507718`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a85077188405b3b1e78f55d6acb20bb9e3dd04d2) Update Rust crate regex to 1.13.1
- [`ecca938a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ecca938ab0c73540f50d540327222bf264728259) Update Rust crate clap to 4.6.2
- [`0b1415f6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0b1415f655ff02676d038d2e586041c12ac93c49) Update Rust crate toml to 1.1.3

## [Prod. Release 1.22.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.22.0) - 2026-07-12

### ✨ Features

- [`586acef2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/586acef295729fdb4c1da12937ee3540c3e08a41) *(lua)* Update LOCATION table to reflect staging directory paths
- [`a8d08935`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a8d08935f9e0bac8926869abebf5f6a8c5f2e652) *(lua)* Add LOCATION table to Lua environment

### 🛠️ Build

- [`2c1c4dd1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2c1c4dd1cf1739b271de91701c6f2b20c1cc43b2) Fix Zoi packages

### 🛡️ Dependencies

- [`28a588d3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/28a588d387d19a6eb2e9c7860a587ad95d9bd79f) Update Rust crate regex to 1.13.0
- [`d6c27ea8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d6c27ea8c54c2f2d2eb8fa4fea40a354ba14f4f9) Update Rust crate sequoia-openpgp to 2.4.1

### 🧹 Cleanup

- [`fe39f7fc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fe39f7fc1e610765a80d0b9e810099fa5af9ece2) Remove MD5 support

## [Prod. Release 1.21.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.21.1) - 2026-07-11

### ✨ Features

- [`39c7ff2c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/39c7ff2c54f115c607c8643c933116b3b68411e1) *(package)* Add install_deps flag to docker build process
- [`d0fabf4e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d0fabf4e2a2785038be36cabd0b57c6f51afc2fd) *(package)* Add zshell API for automatic shell completion management
- [`f6e7f3c3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f6e7f3c34415684f23165010cb6c5e584baa73eb) *(uninstall)* Implement dry-run mode

### 🛠️ Build

- [`cb89599b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cb89599b7257e76072889b55346bae5771bb3fc3) Implement incremental build number tracking

### 🩹 Bug Fixes

- [`8d816a8b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8d816a8bdf16d5e1ada731301e18588e53b2bc82) *(clippy)* Remove redundant borrows and unnecessary to_string
- [`7ed496c7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7ed496c785873237b53c8c49368582b07b065656) *(cli)* Implement dynamic shell completion support
- [`6376f1a0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6376f1a0e307c70c24ab0e18e72d22051ef915bb) *(uninstall)* Resolve correct package file paths during uninstallation

## [Prod. Release 1.21.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.21.0) - 2026-07-08

### ♻️ Refactor

- [`e3b36af8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e3b36af846a67c963bb7b21312ea38c37a8da1e4) *(lockfile)* Implement automated integrity hashing and sync improvements
- [`e8825a09`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e8825a09ee5e964afa9391cd796f3c4ac8e21f31) Unify Cargo.toml for all crates

### ✨ Features

- [`bf4495b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bf4495b78de258b266e28e983588284e995d59ec) Implement parallel package preparation and align CLI with Spec v2
- [`85fe1fde`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/85fe1fde87af41323fe732edd21f62cd43435592) *(install)* Implement two-phase package installation process

### 🔀 Merge Requests

- [`b6d21306`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b6d21306739bdcf8d2fb2a7ec5ebb668360442a6) Merge branch 'renovate/mlua-0.x' into 'main' [!29](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/merge_requests/29)

### 🛠️ Build

- [`a298c533`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a298c5338755fbaa59fb24687f7eff5eb7afcde3) Add Clang as a dep
- [`1adac52d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1adac52d133f056c1e522d8d72c333dd0b588ec1) Add zoi.lock
- [`fcd9c24d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fcd9c24df601642b6ce5994c2e971765eb34054c) Remove Makefile in favour of Justfile

### 🛡️ Dependencies

- [`759d904f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/759d904f0e7b6f99a92f478babe3bf417c253a61) Fix cargo-deny
- [`5485d185`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5485d18578f7c080eceb385a36b8540f4ebadddb) Update Rust crate mlua to 0.12.0

### 🩹 Bug Fixes

- [`6f1fd750`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6f1fd75010071ae97990766b29333001216c1011) *(project)* Ensure absolute integrity and state determinism
- [`84480d57`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/84480d5772c6f24e1392dbbd62e3788ce081f378) *(use)* Add support for zoi.lua detection instead of zoi.yaml

## [Prod. Release 1.20.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.20.3) - 2026-07-01

### ♻️ Refactor

- [`84c979d4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/84c979d4e6f0883856ed5998511d772d3e0bc4fe) *(resolver)* Improve default registry discovery logic

## [Prod. Release 1.20.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.20.1) - 2026-07-01

### 🛡️ Dependencies

- [`c53b2d85`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c53b2d85fa8f1dfa1d0f584918dce4c2be7794d9) Update Rust crate serde_yaml to 0.10.4

## [Prod. Release 1.20.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.20.0) - 2026-07-01

### ♻️ Refactor

- [`76a6602a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/76a6602ae0350baa5122c867bbd6d12dfc50c4a6) Replace deprecated serde_yaml with yaml_serde and improve code consistency
- [`8fbfd747`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8fbfd74756d210112b40d45297dd4a62a0ca0e50) *(core)* Switch hash maps to btreemaps for deterministic ordering

### ⚡ Performance

- [`2723d638`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2723d63899f0524132ea9c84babdceb924785ced) Optimize package verification and registry sync

### ✨ Features

- [`35d2de91`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/35d2de91223aac4cd383523da6796522719e3abc) Add registry type field, local sync, semver ranges, and platform lockfiles
- [`60d83e86`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/60d83e869df46f6b60d31760a7d070575c767dad) Implement Zoi Specification v2
- [`5bb9e3ba`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5bb9e3ba3d97319339d28eb494d7bfe6264065f5) Add optional build lifecycle function
- [`33ca56b0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/33ca56b0d4302d62221116ed189251321c10ed97) *(man)* Add support for multiple manual pages and TUI navigation
- [`6012990b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6012990bc05dc73df07f777d759f116d2351f59d) *(install)* Gate PGP signature messages behind --verbose
- [`6b6f4499`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6b6f4499e3eff645731bac2863f52e39c30c8508) *(install)* Resume interrupted pkg.tar.zst downloads
- [`0b41f4b9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0b41f4b99f56274d9033e766ec9d8cd7bf8c91c5) *(install)* Implement PGP signature verification using registry authorities
- [`c942d6d0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c942d6d0507b033782500a9558da5c29b57d1f93) Add junction crate and improve Windows symlink fallback
- [`999edd63`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/999edd6399d9fe62a639db8267d361f93b5c3f08) *(installer)* Add CI runner support and conditional package recording
- [`0e67f170`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0e67f17083efb8bba91cec429962c126d176b282) *(registry)* Allow optional package and repository arguments for add-advisory
- [`a1ce3227`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a1ce32274b0e48c3526f6e38772385db8613c572) *(exec)* Refactor exec command for full dependency resolution
- [`b66999d4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b66999d47f8a94bd93f75371a2b2faae00c8a1ec) Making packages sizes sync with 'sync' command
- [`f70624ca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f70624caa5b64b353ff8efd5afcd77e082ba0bdf) *(sync)* Add force flag to rebuild databases from scratch
- [`59cc5ada`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/59cc5adaef9187bde74d915df42b2b4a16835c72) *(db)* Add support for sub-package resolution and indexing

### 🔒 Security

- [`e21aa981`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e21aa981d9c9f0dba73532553605fb204af6101b) *(config)* Restrict Lua env for --repo and fix scope/local bugs

### 🛠️ Build

- [`88659856`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/886598560dd393a220242ada1e57135793d563cd) *(config)* Load environment variables during build process

### 🛡️ Dependencies

- [`94fa989a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/94fa989a68db35269c353356c316694681d0d32e) Disable default features for workspace dependencie

### 🧪 Testing

- [`afac14c5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/afac14c5f575bd647ed9724c77fca0780e785477) *(man)* Add integration tests for manual page functionality

### 🩹 Bug Fixes

- [`8cb21a71`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8cb21a7169ed18aab3681005309566700286bf8d) Warn on cross-platform lockfile mismatch
- [`431ad3f1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/431ad3f1ffbef7107f4cb49ca124fa95f773921a) Hash project-local db for registries_hash

## [Pub. Release 1.19.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Pub-Release-1.19.1) - 2026-06-26

### ✨ Features

- [`9ad7ee73`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ad7ee7391d0eea751ad2cd825ac6fc2f184fb0c) *(release)* Bump version to 1.19.1 and update build configuration

## [Pub. Release 1.19.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Pub-Release-1.19.0) - 2026-06-26

### ♻️ Refactor

- [`4b111310`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4b111310d5e2a42168dfeb6f09b68007a5986828) Transition to workspace-based CI and linting
- [`1a449d95`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1a449d95f40b34e6b4934a7af0155437989a6714) *(ci)* Update crate metadata and release process
- [`1fac66cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1fac66cc85e93a780e77fcbce054b49d89338945) Inherit workspace lints in crate configuration
- [`907ad7b3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/907ad7b37cdf239de11ebc9b4559364f9361e154) *(build)* Unify workspace linting and crate structure
- [`db3cf5b1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/db3cf5b12eaa6cccd347ab743bd90935bf591e35) Move Zoi into crates
- [`c0429a8d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c0429a8deff27fc485c2f7b43a5ce471831d2670) *(cli)* Improve installation progress and binary resolution

### ✨ Features

- [`41fa4f49`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/41fa4f49aaf683756f911ebcb866c524c5747863) *(install)* Implement stage-based sequential package installation

### 🏗️ Structure

- [`6a4e9b64`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6a4e9b64ffca8502cccc3ffba615c90628d70541) Add zoi-rs crate and refactor project structure
- [`be6e5532`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/be6e5532c519f57d6212c60f3a24336aa235cd70) *(tests)* Move integration tests to dedicated crate

### 🔧 Configuration

- [`9efd39c3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9efd39c3d02cd50fa05b0307e870b8dae85f2da2) *(renovate)* Enable Cargo manager only

### 🛠️ Build

- [`2763949c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2763949c9158b31e80f3251b230b84112a9e50b4) Add Renovate support

### 🛡️ Dependencies

- [`44b16ec3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/44b16ec3012c1eb2aa8ef1396e1cbb44433c456b) Update Cargo dependencies

## [Prod. Release 1.18.6](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.18.6) - 2026-06-18

### ♻️ Refactor

- [`a2f8f8ef`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a2f8f8ef9086b23c2db7349b4586c412e28284d0) *(hash)* Implement multi-algorithm support and improve sync robustness

### ✨ Features

- [`60d82a02`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/60d82a023b5afeaced4f6673c67656d3773a2699) *(api)* Add filesystem and patch utility functions
- [`2ce286db`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2ce286db3bbdedea439e876b060604bffa0393b6) *(pkg)* Add quiet mode to uninstall process
- [`918d3743`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/918d3743b5a2db9f788dcc2f7dd5d3f3897976cc) *(shell)* Add verbose flag to ephemeral shell

### 🛠️ Build

- [`ace216a9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ace216a9a6b981c0c5f37943030b6df8ab2c541b) *(ci)* Refactor CI/CD pipeline and build scripts
- [`28cc1992`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/28cc1992124423cbf9629900330629c336902b53) Add debug build support to Justfile and Makefile

### 🩹 Bug Fixes

- [`35cb825d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/35cb825d86765fc2b7e641fd4bc283313f7bdb2f) *(update)* Accurately display download and net sizes
- [`fe1174a5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fe1174a5842d6bc0f9d37fd9be5dbc0ef0083d8b) *(purl)* Implement local resolution support and bypass PGP verification in tests

## [Prod. Release 1.18.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.18.4) - 2026-06-13

### ✨ Features

- [`50ba7186`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/50ba7186939060d8ec12492feef8ac2275b03bd9) *(pkg)* Add 'revision' support
- [`08887459`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/08887459b6da08336fd556edbb79fae049c781fc) *(cli)* Add clone command to clone package's git repository
- [`f7682132`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f7682132501710249b23abfbe0e4c452c43be921) *(sandbox)* Implement native Linux sandboxing with Bubblewrap
- [`aa6486b3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aa6486b3a143a0ee8bca43b9efa955c169115ab1) *(cli)* Add verbose flag to 'exec' for execution details
- [`3a74eaf3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3a74eaf31e861709131c83daab2704a12d3d5a89) *(install)* Optimize git clone operations and refine non-zoi dependency resolution

### 🔧 Configuration

- [`4df95a58`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4df95a58ccab9fbc8cf1829428fcbf012fc0820d) *(build)* Update Justfile to use env
- [`cd9aafcc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cd9aafccc37317e41cc8e7cc075f5dc588e7ca02) *(build)* Update installation instructions in configure script

### 🛠️ Build

- [`736464d8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/736464d83af653a4f27bf94f8f23c5ef30748c19) Add deb and rpm package support [#29](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/29)

### 🩹 Bug Fixes

- [`e07ab0a0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e07ab0a020e5d05b59a2f1eaf07a542d68aa62c9) *(cli)* Resolve missing command output colors

## [Prod. Release 1.18.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.18.3) - 2026-06-08

### 🩹 Bug Fixes

- [`8a43b1b9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8a43b1b9901cf73d53e6d952e3cbdcdaeb575198) *(lua)* Add retry mechanism for file downloads

## [Prod. Release 1.18.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.18.2) - 2026-06-08

### 🛡️ Dependencies

- [`63478ae4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/63478ae47af738d05862f0b03d2d5e0f09f1f969) Update Cargo dependencies

## [Prod. Release 1.18.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.18.1) - 2026-06-08

### 🩹 Bug Fixes

- [`231ed98d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/231ed98d6ec72c4a6140288c35e75860a8c61e75) *(package)* Resolve Docker panics and metadata file extensions

## [Prod. Release 1.18.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.18.0) - 2026-06-07

### ♻️ Refactor

- [`345e706d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/345e706dbee2ad1f0a7194c17d2c7030fbe7ce2d) Replace expect with proper error handling
- [`71baa740`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/71baa740846056ec0f988c85ce78e0a62e91c186) *(pkg)* Improve robustness of Lua integration
- [`53700608`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5370060816091da3a0b2881e3768f97905c071dc) *(registry)* Remove official registry-specific naming from init command

### ✨ Features

- [`4ea1d36e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4ea1d36eafde2400ecb8ef40cfabca2386222341) *(package)* Add --fakeroot option to force root ownership
- [`8251829f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8251829f9e2d477b62cee09d5c28cb585fb37a9c) *(package)* Add inspect command and refactor Lua API modules
- [`7ae42277`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7ae4227724c1cb15cfdb4523133a01dda83c92d8) *(pkg)* Re-add and integrate display_updates for important package notices

### 🎯 UX

- [`fd1faebc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fd1faebcff3f7c39459951634c7d146ade130d7f) Remove newline at start of update all cmd

### 🛠️ Build

- [`a97e35ca`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a97e35cad7fc7279c47ac5fddb6eb5e585f16ae9) *(config)* Add Justfile for project management and update configure script

### 🧹 Cleanup

- [`edb2c2e5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/edb2c2e548aa305f743c09b66013a21964f5c137) *(pkg)* Remove unused Declarative install reason

## [Prod. Release 1.17.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.17.0) - 2026-06-04

### ♻️ Refactor

- [`ff4d1264`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ff4d12647fcadcc823c268d471f5b4b44ee658b9) Improve CLI UI and package extension management
- [`cc3c825d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cc3c825d8d6eb87cada2619eb7b2fe39cb4a2aa8) *(audit)* Transition audit log to structured JSON format
- [`ff360e5d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ff360e5d964dcb489ef24d04ba954b2a92439b1d) *(cmd)* Remove pager implementation

### ✨ Features

- [`cc45e1b8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cc45e1b8052771ead74b37ae1617b8b51d379980) *(shell)* Improve tab completion with context-aware package lists and descriptions
- [`84415d07`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/84415d078436e58d30fbb6375a01d3a650d33b27) *(pkg)* Implement just-in-time privilege escalation

### 🩹 Bug Fixes

- [`76989c2e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/76989c2e060c9bf1aebf55ab36c3b39b16701f40) *(audit)* Correct history export format and fix test tampering logic
- [`e2ef0c82`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e2ef0c8237b030b577733287156bd3d10b159590) *(cmd)* Make uninstall scope consistent with install and clean up UI
- [`07ec18a4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/07ec18a4c94d53128b63d66e70fef8048d7fe4ee) *(hooks)* Resolve builtin security warning and fix loading precedence

## [Prod. Release 1.16.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Release-1.16.0) - 2026-06-03

### ✨ Features

- [`eea89e18`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eea89e18d93d3f073bf5024b9f8116fb478c2353) *(lsp)* Add Lua language server support for package definitions
- [`4b03d940`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4b03d940c4ac8e66d36eb3aab2f2d7ec9a55226f) *(registry)* Add registry management commands
- [`31bea2a7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/31bea2a7e2def45477542b2a907c77983ef00788) Add Zoi use command and project task runner enhancements

### 🛠️ Build

- [`f95c5609`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f95c5609485433b3ee1ac749e73d769eab1670bf) *(docker)* Migrate base image to Arch Linux

### 🩹 Bug Fixes

- [`6780dd73`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6780dd7319cf2330bb0b6fd6f3fa64ef93b6b370) Correct cli test
- [`ee08fd62`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ee08fd62cf594667c2f88521fe890be5b4f12d47) *(sync)* Enable HTTPS and vendored-openssl features for git2

## [Prod. Release 1.15.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.15.0) - 2026-05-26

### ♻️ Refactor

- [`bd09149a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bd09149a2797b7cf0b58d9cfa181c0f1295d9294) *(remote)* Refactor remote registry fetching and enhance error handling
- [`24733722`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/247337220b6bc520c4bf6667931d561628cd48a2) *(core)* Make PluginManager optional and add remote verification
- [`2f7d5a91`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2f7d5a91e875980a497709b4eb77e8af5862a64f) *(build)* Refactor build script and reorganize builtin asset paths

### ✨ Features

- [`9e59061a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9e59061a3c2dea62da0206178b756d5f0f78d72e) *(policy)* Implement centralized security policy distribution
- [`75d19616`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/75d19616958520c8f34253fe874723af5fa8b1b0) *(show)* Update show commannd
- [`67cdee4d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67cdee4d3e778de9a4661455aca82f8a955c9b40) *(deps)* Add slice accessors for dependency groups
- [`9f79a2f4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9f79a2f4b72c2dc3d902705c061d63dbad0c7f15) *(hooks)* Add builtin system hooks for caches and ldconfig
- [`158b846c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/158b846c1e5618436dfa574a9718da48a7fed388) *(sync)* Add system git fallback for package sync

### 🔒 Security

- [`be63c4b6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/be63c4b68ca22c8adc95569af39c56e37c38176d) Harden system against untrusted code and path traversal

### 🔧 Configuration

- [`367f171a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/367f171a039cbccdd7f0eba7678e0632e954adbf) *(pgp)* Include built-in PGP keys
- [`8c593901`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8c5939018339e7b2a655bba0aeafa1cfe826a7b9) *(cargo)* Refine crate package exclusion

### 🧪 Testing

- [`0d025c2c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d025c2c9aef8c41ea7dc5a0da8a9f7dacdbc8df) Add tests for policy merging and path validation

### 🧹 Cleanup

- [`aa6288c4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aa6288c47b29b1b4da54a5e31c8b9c433572379f) *(system-config)* Remove declarative system configuration feature

### 🩹 Bug Fixes

- [`a84590f9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a84590f9bf61c034bac5d7fc7b44040869a354c3) *(scripts)* Resolve makepkg permission error for temporary directory

## [Prod. Release 1.14.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.14.0) - 2026-05-22

### ✨ Features

- [`a1453164`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a1453164b016488e31f61cdaff5f033152c8e4fc) *(pkg)* Add macOS .dmg/.pkg extraction and .app handling
- [`48b345f2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/48b345f29f868ee5f6216387a3cf9684e263e40c) *(purl)* Enforce repository path in PURL resolution
- [`56c0dfd4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/56c0dfd4e272d6b65fcd11f3b6c1129de395a3f7) *(cli)* Add PURL support and new validate command
- [`260c4152`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/260c41521e097c88b4b8e22e79ff86657387809b) *(pkg/purl)* Add PURL package management and validation
- [`fc0b6e6a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fc0b6e6acba2c35399b29792bbe3cd2193c9ea74) *(hooks)* Add directory-based triggers for global hooks

### 🔒 Security

- [`719a2046`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/719a2046bccc5495739f71ff126c5eed636ab799) *(mini)* Disable plugin loading to prevent untrusted code execution
- [`58e01379`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/58e01379ae3df3e8c599c870919bbbf932a3c8f3) *(zoi-mini)* Implement checksum and GPG signature verification for zm scripts

### 🛠️ Build

- [`4435fa71`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4435fa711d3eccfba1aef488e4cea8308d47c8fc) *(pubgrub)* Update integration for 0.4.0

### 🛡️ Dependencies

- [`849d9fd5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/849d9fd59594550469778b66670ce27ecf049408) *(cargo)* Add purl dependency
- [`8cb76861`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8cb76861b09f4275ed7dc0cd5bb68882a8c2ed02) Update Cargo dependencies

### 🧪 Testing

- [`37d45593`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37d45593b4aed7d22c52ed42392fe712711b3287) Add tests for helper command
- [`92561dbb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/92561dbb975217f3214da35ff281d7303497fcdf) *(assets)* Add package and advisory test data

### 🩹 Bug Fixes

- [`100e7b56`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/100e7b56eebca300f7439a9affbfd46b6c5c93f2) Correct purl test expected package output
- [`2ad815cb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2ad815cbe2ba3466d0026d88c73c9ebdf1405c22) Correct tests path
- [`5cb085a5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5cb085a594d738e73aa4d82d20699eb741fbadd3) *(sync)* Resolve git2 API breaking changes

## [Prod. Release 1.13.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.13.0) - 2026-05-14

### ♻️ Refactor

- [`0c9ae652`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0c9ae65291f9141a77b9ca8f9a64ef7313838b9f) *(timezone)* Isolate Unix-specific timezone management

### ✨ Features

- [`e19e8d25`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e19e8d2566046c964baeccdb5f6279e019f0cbe0) *(mini)* Enhance Zoi Mini with aliases, shim support, and caching
- [`c2d200cf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c2d200cf13c11dfc81b67b75ddd87752e4f37359) *(mini)* Add minimal package manager
- [`db4f6225`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/db4f6225c8cc8182713d99c52f30f0cd562883d0) *(zoi-mini)* Add platform-specific app entrypoint scripts

### 🛠️ Build

- [`d0b4ae61`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d0b4ae618694021569537321842ec2f8eeccd646) Revert release opt-level to 3
- [`71e17a76`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/71e17a76e90de0c953071303ae781b7fc37ba882) Consolidate release profiles and optimize binary size
- [`a2060cc1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a2060cc16bd340b452a29b26e2062a7164018f96) Remove FreeBSD and OpenBSD support
- [`3a78e1f1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3a78e1f1e833979919c96cbe50bd4a3a35d2beee) Make build script builds and install all project binaries
- [`293f956e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/293f956e0348e9f26c7d3480ae5461d297d8a126) *(build-system)* Add zoi-mini binary and integrate into build

### 🧪 Testing

- [`43d0a6b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/43d0a6b7b100f70752ff33e5d6b4b85c3171cb1e) *(pkg)* Add tests for package resolution and mini-resolver

## [Prod. Release 1.12.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.12.1) - 2026-05-07

### 🔒 Security

- [`e1f1c576`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e1f1c576338621bc4eb7a9e27f2d530d942c31fe) *(registry)* Revert changes on signature verification failure

### 🩹 Bug Fixes

- [`63f20fed`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/63f20fed1d63e0360065adc482307c5e80482d25) *(dependencies)* Isolate mutex guard acquisition

## [Prod. Release 1.12.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.12.0) - 2026-05-07

### ♻️ Refactor

- [`7237a172`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7237a1728d4bbbd5015fef9802290c1ce3426608) *(sync)* Refine command output and remove auto shell setup

### ✨ Features

- [`7c1bc785`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7c1bc78588af14a47a98554433e461196787649b) *(pkg)* Improve installation robustness and registry sync speed

### 🛡️ Dependencies

- [`5eaaa06e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5eaaa06e3382e819606dd308d7f136cdc0b09e26) Update Cargo dependencies

## [Prod. Release 1.11.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.11.0) - 2026-04-25

### ✨ Features

- [`3762b020`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3762b020010bc5a7fc14ccc9974720f7fb859590) *(pkg)* Add reproducible installs, transaction inspection, and mirror support
- [`b7cabb92`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b7cabb92df28273f8781954aa5af85eb763e3b24) *(pkg)* Add interactive selection for installed packages

### 🧹 Cleanup

- [`b2184449`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b218444913f523a63cd36db489a452768b69ac76) *(clippy)* Address collapsible_match warnings

### 🩹 Bug Fixes

- [`0d8f8dcf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d8f8dcffce128bd240f8e289c27571743c65077) *(pkg)* Harden extension lifecycle and runtime state

## [Prod. Release 1.10.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.10.0) - 2026-04-02

### ✨ Features

- [`72383ab0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/72383ab07f81dba73a6846f8c0006f665fcd2d26) *(ux)* Standardize install/uninstall/update preflight, explain, and bump to 1.10.0
- [`3b012639`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3b0126397ffe7d0dfaa6b2c517ca75d1d83ff3d0) *(migrate)* Convert Scoop manifests to full pkg.lua scaffolds
- [`fdaff7a7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fdaff7a7cf872159a82794006b4f636fe8029999) *(install)* Enforce frozen lockfile and audit chain verification
- [`c4286f94`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c4286f943e671e46364192b9fc32e4c63ec509cc) *(lib)* Enhance public API with typed options and resolution
- [`e85976e3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e85976e384fd2b2bfc4c64143bd380ded8aec441) *(config)* Add parallel jobs unoverridable policy

### 🎯 UX

- [`13757b5f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/13757b5f1346c8b364e726f949b4974292ba26b4) *(install)* Add --verbose flag for package origins and preflight info

### 🔒 Security

- [`34b251bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/34b251bb3b28c7e76ecc319b53ca99e134a447a2) *(policy)* Enforce allow/deny and license rules

### 🩹 Bug Fixes

- [`415ed63f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/415ed63fa28b93290701dcb9d1f6a2dd2cd63cc9) *(resolver)* Improve local package and channel resolution

## [Prod. Release 1.9.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.9.4) - 2026-03-28

### 🎯 UX

- [`8456e3b5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8456e3b54f97a19be34d1edaec1a22f543fea669) Thingy thing

### 🩹 Bug Fixes

- [`8dadb430`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8dadb430fe035b5238afddc9a8086617baaf0c9a) *(pkg)* Improve file download and symlink handling

## [Prod. Release 1.9.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.9.3) - 2026-03-23

### ⚡ Performance

- [`96429f2a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/96429f2ac75238bda6a80ea5c8231c8da4b79dfe) *(pkg-resolver)* Optimize dependency resolution with caching

### ✨ Features

- [`e1cce9d1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e1cce9d1815ba7565250131be7a09cdcbf721854) *(pkg)* Enhance system info and project handlers
- [`f3c18166`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f3c1816648b9b37fda49051f2933e5840e97b404) *(plugin)* Add extended Lua plugin APIs and project install hook
- [`ab830cda`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ab830cdab6f8a0ced2d54e50247ba609ae1e6e8e) *(list)* Add option to show outdated packages
- [`1212f579`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1212f579cfdb7242a8ea5adfe38f3fb6d1cc5de9) *(pkg)* Add platform filtering for package builds

## [Prod. Release 1.9.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.9.2) - 2026-03-21

### ✨ Features

- [`a7b0cb0d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a7b0cb0d84e85684ad9f6fed7529902a1465e5f8) *(docker)* Enable GPG signing for Docker builds

## [Prod. Release 1.9.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.9.1) - 2026-03-21

### ✨ Features

- [`90fab8eb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/90fab8ebdddfcbb46e953ae86825a698080b9ae8) *(security)* Implement sub-package advisories and enforcement policy

## [Prod. Release 1.9.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.9.0) - 2026-03-21

### 🔒 Security

- [`e1f69d65`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e1f69d65af4e0e0420939a2f62bde5ea6dd24f5b) *(audit)* Add security auditing command and vulnerability checks

## [Prod. Release 1.8.8](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.8) - 2026-03-21

### ✨ Features

- [`31ac13f0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/31ac13f0651b51ba60680bf3c64100343ddfa692) *(pm)* Add dynamic sudo handling for package managers

## [Prod. Release 1.8.7](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.7) - 2026-03-20

### ✨ Features

- [`dde1d5ea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dde1d5ea26b1c4e90715eb549f0dade0879e3dd9) *(build)* Make build type optional

## [Prod. Release 1.8.6](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.6) - 2026-03-19

### ✨ Features

- [`c1f19fe0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c1f19fe01c6ad3a44863d689896029367bfe7453) *(package)* Add Docker build method

### 🩹 Bug Fixes

- [`41bcf584`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/41bcf5842ffcc985e644c9fad1923aab9b8b5b02) Bug from tests

## [Prod. Release 1.8.5](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.5) - 2026-03-18

### ✨ Features

- [`963fa189`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/963fa1897ea0890212f0cd4745bba28f9350238f) *(pkg)* Add automatic build dependency installation

### 🧪 Testing

- [`a0ee82eb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a0ee82eb2a2225e0886b1440bb3752ef36d9266c) *(service)* Improve service management testability
- [`90c5353b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/90c5353bcea6edc1532535c1c9143cf0efde8632) *(pkg)* Add comprehensive test suite for package modules

## [Prod. Release 1.8.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.4) - 2026-03-08

### ♻️ Refactor

- [`cfb5b4c2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cfb5b4c260e535862c93f1ca9d5fe8b1e7946975) Better code i think
- [`17d59d32`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/17d59d3233b224f78e705cd2f6ecb72d26595c46) Centralize HTTP client and optimize registry sync

### ✨ Features

- [`8ceeb3e6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ceeb3e6e001f444655e851147f509846fe21c1e) *(install)* Allow specifying exact package versions for install
- [`ce3ae5fc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ce3ae5fcb0e08d6fb10e127f4ca4af3807ab512b) *(resolver)* Implement semantic version range parsing

### 🩹 Bug Fixes

- [`d5ace88e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d5ace88e4c813caded07b46e475ef91e0bc4ea7c) *(pkg)* Correct dependency version ranges and install scope

## [Prod. Release 1.8.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.3) - 2026-03-07

### ♻️ Refactor

- [`d8d9664d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d8d9664d86b1848d7193338731d445d0c3a28788) *(http)* Centralize HTTP client creation and add user agent

### ✨ Features

- [`b2eaaf91`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b2eaaf912dfc2ab50a57e0ef152b3ee5343402ef) *(install)* Add --build flag to force source compilation
- [`5ca22088`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5ca220886542a3c4a104348b188862707d3aac7d) *(install)* Skip already installed packages during installation
- [`3833356c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3833356c8b26e1061ef820b5bca5b6db7c40be97) *(lua)* Allow functions to resolve paths relative to BUILD_DIR

### 🩹 Bug Fixes

- [`daaac2cd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/daaac2cd01417722352a6183f8bcaaa2a68de2de) *(install)* Make --repo flag work

## [Prod. Release 1.8.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.2) - 2026-03-06

### ♻️ Refactor

- [`6ff3d7d1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6ff3d7d1fe2718819f2350ee504228ba8fac3bb0) *(db)* Consolidate package updates to local database

## [Prod. Release 1.8.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.1) - 2026-03-06

### ⚡ Performance

- [`45f92026`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/45f920266b1b1c7eecfcf5887c394c62c13f6df3) *(hashing)* Stream data directly to hashers

## [Prod. Release 1.8.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.8.0) - 2026-03-05

### ♻️ Refactor

- [`ea340793`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ea3407936682f2728d93297c12a1d6bf0c4f9e49) *(doctor)* Integrate external tool checks into doctor command
- [`83a4527f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/83a4527fc9d7c92e857708ac44e5942c84278ffb) *(pkg)* Refactor package resolution and installation flow

### ✨ Features

- [`90d072bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/90d072bba65b83d8114cc4585edeb2a08708e637) *(pgp)* Allow non-interactive GPG signing with passphrase
- [`f3b6e84a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f3b6e84a0e3ff3115a83ff41c1a4f3b89fb22184) *(completion)* Provide package descriptions for shell completion
- [`a6a41cf7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a6a41cf7c00a79beef59c376b6055a3c677994f5) *(plugin, config)* Add shim version hook and configure rollback default
- [`b2886049`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b288604923e2b80e1460bed9cd5cd4a05ff5c3e1) *(telemetry)* Enhance data collection and status output
- [`65cfb770`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/65cfb770b4f346bf4aeb280355f6d020c562ef56) *(pkg)* Persist and optimize dependency resolution
- [`62fe854c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/62fe854c1a6807547dba3040e5dd4b2c4d6bace3) *(system)* Extend declarative configuration with advanced options
- [`b95f5ced`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b95f5ced49693a042058123d5a46d51eb57fb3d9) *(system)* Add declarative system configuration
- [`5fea727b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5fea727b10e1ebb700fa88ca6f2e45517d72d26a) *(pkg)* Implement package shim system
- [`779b9d4c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/779b9d4c833a80c527126ebc2b2e63aa6780cb70) *(pkg)* Add file system build operations to Lua scripts

### 🩹 Bug Fixes

- [`97034c5b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/97034c5b7ecada83b37337a5258533b498a4430f) *(pkg)* Refine package path handling and dependency resolution
- [`ba52a509`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ba52a509db8f05aa6e7e374fa03123d60262f267) PGP

## [Prod. Release 1.7.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.7.0) - 2026-02-27

### ✨ Features

- [`693e3da1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/693e3da114ea520d138b5e9f5d55bc2659bd528d) *(completions)* Add dynamic package name listing
- [`67682ccc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/67682ccc71789c36612e25b031b4c3c7c1dd61d3) Add zig package manager
- [`82f98728`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/82f9872823676ddcc5ebcdbf49a85b7853d6ec45) *(cli)* Add 'provides' command to find packages
- [`29c04abc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/29c04abc52011c995fb1975a1f422d4408e2ea7f) *(service)* Add package background service management
- [`69c036a0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/69c036a0c5b4a863f0f84f3834b1fef35c17fed7) *(cmd)* Add dependency tree visualization command
- [`30e7eb00`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/30e7eb00265ed874724996e2894df2de7b18ed46) *(cli)* Add project development shell command
- [`f0c13153`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f0c131534dde41ec1dfe53502cb829806ad7a8f7) *(shell)* Add ephemeral shell for temporary environments
- [`0c8247b3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0c8247b3057baf089f82bdc38c5edbe452b9da20) *(cmd)* Add dry-run flag for install and update
- [`49e07304`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/49e07304efeb21f1dab541ca05e13569662dddde) *(search)* Add global file search
- [`817d2c8a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/817d2c8aa8c7fed0458857013fff2f7d8bbb59e5) *(uninstall)* Add recursive uninstall for orphaned dependencies
- [`aca4f59c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aca4f59c13b77e02073f88993f20bae8794e8f12) *(list)* Add --foreign flag to list packages
- [`e9ab60d1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e9ab60d1304876c266bb7702dfceae9509be3fa3) *(resolver)* Integrate PubGrub for robust dependency resolution
- [`96da55a1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/96da55a1d6bf5d6c76454abe085b25a5fdbad53a) *(hooks)* Implement global hook system
- [`19e6bf8a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/19e6bf8a143f9a0b30e5599744ece7ba90157a0d) *(pkg)* Add downgrade command
- [`0ad99763`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0ad99763e897cfd9e6e21d8e0614b9021ece2bc8) *(pkg)* Add global offline mode and cache commands
- [`ae534b6f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ae534b6f0b3566478c912cef1a527a5236ff6773) *(pkg)* Add 'mark' command to modify package installation reason
- [`e37640de`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e37640deb40b5be6bcb885ad967fe046a4c546b0) *(db)* Enhance package tracking with sub-packages and scope
- [`c7d582a5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c7d582a5838d59307edba7c509943f4fcb56848f) *(pkg)* Add SQLite database for package metadata
- [`2bd86b03`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2bd86b031823b610daa390c1dc57414ad2487cb9) *(sysroot)* Add option to define alternative root directory

### 🎯 UX

- [`c8a5a6fc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c8a5a6fca96932dcc542115aea37e7ff2c0791d8) *(pkg)* Enhance multiple package selection with table display
- [`f190426e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f190426e5c9e3be19726d5be15b9c18723469715) *(cli)* Suppress zero size output in install and update commands

### 🔧 Configuration

- [`4edfde40`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4edfde40f6327a26d402c00a1f6dad811971e54d) Add configurable offline mode and package directories

## [Prod. Release 1.6.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.6.0) - 2026-02-26

### ♻️ Refactor

- [`fae24d79`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fae24d794b97ed3931d08bc4531b154cc839576e) *(symlink)* Centralize symlink creation logic

### ✨ Features

- [`2e6c8f09`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2e6c8f095a2d6b9ef116fae942f24fe8d8df247f) *(pgp)* Add support for builtin PGP keys
- [`e6c30e92`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e6c30e92a5dc51bf9f9fbaa97377e25f274f1a41) *(security)* Implement PGP signature verification for registries
- [`94ddc3d9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/94ddc3d9c223cc0d1363ce4c5336f2d46e2eee8e) *(doctor)* Add orphaned package detection
- [`9e8ea866`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9e8ea866868a2609efff78a0e7c7923dee39c878) *(audit)* Add package operation audit log and history command
- [`b19c5f60`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b19c5f601be5978c1950646dd1d2bc5646c9f621) *(search)* Add interactive TUI and result sorting
- [`4416e80f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4416e80f224d706b6f676d8a873b551f70efc63b) *(plugin)* Introduce Lua-based plugin system
- [`dc9c2fa1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dc9c2fa1ed4d3bfeb726a78996b33c2733b5cb7c) *(pkg)* Expose package directory paths to Lua
- [`cb4b4213`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cb4b4213f0cb3fea9e604ec1c159b47bdc954120) *(lock)* Implement advisory file locking
- [`8bd581c2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8bd581c269832172c7c020cdbba766d44be2a6d9) *(archive)* Add support for 7z, RAR, and DEB archive extraction
- [`951812b5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/951812b5d9728f61661954e1e8efb9b22d9eb8ec) *(pgp)* Add key validation and status display

### 🛡️ Dependencies

- [`a9ac743e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a9ac743e33b2fc36dc250c59d7cfe3129fa997e8) Update Cargo dependencies

## [Prod. Release 1.5.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.5.0) - 2026-02-22

### ♻️ Refactor

- [`6ab1bdb9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6ab1bdb95f5f45feed65caaa1dbd45db256515c5) *(shell)* Abstract shell command execution

### ⚡ Performance

- [`ecbf459e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ecbf459e82c6965587336071acc1f5fde0b2a558) *(sync)* Synchronize multiple registries in parallel

### ✨ Features

- [`9c944f32`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9c944f321643f60001260b039c0b3eb9e2b30973) *(cli)* Add dry-run option to autoremove and clean commands
- [`e6fe6546`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e6fe6546a3c25a5fc71194597fc292f320dc3884) *(doctor)* Add package and PGP health checks
- [`006a970f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/006a970f88bb401deeba7c107f44aab048ab825a) *(lua/utils)* Add file system and archive utilities
- [`52844e54`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/52844e54f72fa1f5052fa77f9928e8f7994ada33) *(cli)* Add --registry filter to list and search
- [`79afbc1e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/79afbc1ef7229d4517afe1a58e9040fb66664b23) *(install)* Enhance file conflict detection
- [`c11557af`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c11557af3c2e9f90e55e68bdd24776d444569c9e) *(pkg)* Allow configuring max package resolution depth
- [`5ef69669`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5ef69669d81a4a9461cbc33ce23b1cdcc33f83b5) *(uninstall)* Add 'yes' flag for non-interactive mode
- [`d44781cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d44781ccb6d1a90ba91e5c82dcf425e317eba0ff) *(pkg)* Add Arch User Repository (AUR) support

### 🎯 UX

- [`e71e7116`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e71e7116e5438d7fa5fd4f97f1094721f6990358) *(install)* Enhance install command with detailed progress and summary

### 🩹 Bug Fixes

- [`e5491c15`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e5491c15c7e4991ca24370703709341ff381cc3b) *(sync)* Dynamically determine remote default branch

## [Prod. Release 1.4.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.4.0) - 2025-11-11

### ♻️ Refactor

- [`fc7c91b6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fc7c91b6f35d602465e704781a06981e127b3719) *(cli)* Standardize error handling
- [`7eaba87e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7eaba87e7d5dd3f4d276bc37409bfaaba01533af) Use `unwrap_or_default` instead of `unwrap_or()`
- [`b7ac1f98`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b7ac1f98c0885c64f1e16db21d44c98f50ead451) *(pkg)* Decouple package download from installation
- [`866027d6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/866027d66ecd4073d7798cbf3779390b3c3445d3) More good code
- [`b6162b26`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b6162b261c6c176b309991fecc3f7eaa53fd1ca0) Better code i hope
- [`c8d46e73`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c8d46e7352677d59f6a19c4a16d21d48b9d71664) Merge 'setup' command into 'shell'

### ✨ Features

- [`33522fde`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/33522fde7c9cb8526561fef844758d853a4d572d) *(pkg)* Enhance package resolution and parsing

## [Prod. Release 1.3.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.3.1) - 2025-10-31

### ✨ Features

- [`d175dbe4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d175dbe41a26a3baa7632597a53e3a453edb9267) *(pkg)* Add support for typed build dependencies

## [Prod. Release 1.3.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.3.0) - 2025-10-29

### ✨ Features

- [`93eec4d0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/93eec4d0519e68c889efd0a4d45476a8e0d6b501) *(pkg)* Implement package replacement, provides, and backup
- [`629401d6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/629401d63d10e8cfaa29246a2879ee8aa7a31882) *(Lua)* Add support for  in package sources
- [`1f803d30`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1f803d300901e997f63de1ead4b28607818ec087) *(pkg)* Refine package management UI

### 🔒 Security

- [`292e1055`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/292e105556d7cdf89d013f5d7607d53cb9b8c384) Closes #26 Docker image vulnerability [#26](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/26)

## [Prod. Release 1.2.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.2.2) - 2025-10-27

### ✨ Features

- [`0c1bbdb5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0c1bbdb5bbbe512ba6f8a5365bb908763368d144) *(pkg)* Add 'output_dir' flag to 'cmd'
- [`e3761bf1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e3761bf1870ff9bf2b9f285e23542929f67846c9) Remove 'build_date' from 'manifest.yaml' in 'pkg.tar.zst'

## [Prod. Release 1.2.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.2.1) - 2025-10-26

### ✨ Features

- [`68ba7531`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/68ba753115e0edc672f84bae176aa59e9f80c562) *(db)* Implement package database write protection
- [`2f51a4eb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2f51a4eb488f16db665aef1fb560adf7b7720227) Remove 'sync' from 'update' command
- [`8ca49d37`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ca49d37eef66c3cedffb25c173f4194edb99b73) *(package)* Implement test command and build integration

### 🩹 Bug Fixes

- [`689097f6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/689097f60a2482ddb41d59d1f321f34b98b52db3) *(upgrade)* Retain temporary directory for fallback upgrade

## [Prod. Release 1.2.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.2.0) - 2025-10-25

### ✨ Features

- [`14299154`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/14299154c447d90d27d61e8ccbf45a77c49cb033) *(deps)* Support sub-package dependencies
- [`0316d725`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0316d7250f364682611536abb91aa664fbe60ac2) *(pkg)* Implement uninstall sub-package logic
- [`d727b611`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d727b61196c848f0edf9028c65a0505c0e45bb67) *(pkg)* Implement support for split packages
- [`5539f72b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5539f72b449083a168eed9112870de25252f8a01) *(project)* Introduce new zoi.lock format and verification
- [`c4ad6c23`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c4ad6c23f916d97d2b1bf62e25854b5d8bcfd040) Add Unkown license custom warning message
- [`38d05fa6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/38d05fa62066edf60e28f57fb17e65bc43ba1edf) *(doctor)* Add doctor command for system diagnostics
- [`fea027b8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fea027b861563b5d8a798e7856232d395d90df6c) Better error messages
- [`422dc3a2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/422dc3a24d028bfe5a933682f449c89882f5cb1c) *(pkg-policy)* Implement package installation policy

### 🧹 Cleanup

- [`b565356c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b565356cfcba0dac6d30593aa485dbea8e8f32f1) *(build)* Remove redundant completion and man page binaries

## [Prod. Release 1.1.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.1.1) - 2025-10-22

### ✨ Features

- [`92ece8b2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/92ece8b2c94befee78e2b76798edd784927cecc8) *(install)* Implement file conflict detection and auto-overwrite

### 🩹 Bug Fixes

- [`9d1afa6e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9d1afa6eb2fa5a70051ee3de125f9af34609fb61) *(uninstall)* Resolve path placeholders

## [Prod. Release 1.1.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.1.0) - 2025-10-21

### ✨ Features

- [`f9a8fec0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f9a8fec0585634fcdca0530a7358cfa62bec252c) *(install)* Add option to specify package build type
- [`212aaf34`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/212aaf34d69969b6ca8e00ba654a2674ef466f62) *(registry)* Enable extensions to manage registries

## [Prod. Release 1.0.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Release-1.0.0) - 2025-10-21

### ♻️ Refactor

- [`36698b47`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/36698b470ad558d7e171924ddd9bef492a6e514f) Remove 'zoi build' command
- [`2d50aa80`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2d50aa8026d3fbf0360e054cf33332551bc0e45e) Remove patch upgrades and generation
- [`b4439f5b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b4439f5b0e1966f6c8240157be807bc48525face) *(rollback)* Improve package resolution logic
- [`5839426a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5839426a0459933063b0f7467d3a347edaa395ac) *(pkg)* Centralize package name resolution
- [`abe098d0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/abe098d04b203a110fc257fe08af5903d10005d1) *(project)* Use anyhow for error management
- [`55db2436`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/55db2436d338eac85cc6df426ea1b38725c140d7) *(pkg/build)* Use anyhow for error handling
- [`6d64c990`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6d64c990968209d350c618f53a176f7cf43412df) Establish core utilities and package configuration
- [`70d7a488`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/70d7a4881946b9434a60e8f1a0e2526697fe58ce) *(lib)* Simplify package management library API
- [`f6894ee4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f6894ee45e09000c499d3e28d0b630be5173a71d) *(pkg)* Move update logic and enhance version cleanup
- [`a07a5d8d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a07a5d8df090d1d82babb470bb775aa72c05ea75) Remove Library, Config and Service package type
- [`139e35f0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/139e35f00e243dbab69b662be3bf0e88fe37137d) *(pkg)* Revamp package definitions and build lifecycle
- [`45f69926`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/45f699269bb311fe67a90b05b4f2d048bf988569) *(pkg)* Streamline package lifecycle operations
- [`9f30abc4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9f30abc4fc421e5963dcf6ae05fe5e4a6dabd02e) *(pkg)* Enhance package execution and extension handling
- [`221223bc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/221223bc598e49752521671813a48044ca3a677c) *(pkg)* Improve package pinning logic
- [`38b40ccf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/38b40ccff33040dc422883abef304d376d8d21b4) *(pkg)* Enhance dependency resolution and autoremoval
- [`443384ad`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/443384adedbb78611ca6e9b128fcea808defa451) *(install)* Implement version-aware package installation
- [`17a3a952`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/17a3a9523ce921aeee762b743b18b5e49c0da83d) *(cmd)* Standardize CLI command definitions and package resolution
- [`a71c7051`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a71c70512599f539be3f6e9b78cb59b38106a77e) *(core)* Overhaul package module and type definitions
- [`48b8b351`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/48b8b35147623f3560c9affc6b79038d0cefb983) *(install)* Modularize package installation logic
- [`284d987a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/284d987a2a2b2d7d452e26d9dfcf15d620559b55) *(cmd)* Handle optional repo name for warnings
- [`8c30ac0d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8c30ac0d1aaa2e8cd2b29e31611d628917ad70fd) *(pkg)* Revamp repository configuration and sync
- [`668748eb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/668748ebee99c307405d45cf74787ff96cafeb87) *(pkg)* Improve package retrieval with repo filters
- [`8a513316`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8a513316cea05da7d696c87e730d5f3469d6136c) *(utils)* Refactor PATH environment variable check
- [`321755ee`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/321755ee6861b9e42782039b46b5f05e636c44cc) Rename Zoi-Pkgs to Zoidberg
- [`8ba3abbf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ba3abbf9d99b463f386532ab776c36d062d1016) *(pkg)* Pass resolved version to Lua parser

### ✨ Features

- [`635bf5c0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/635bf5c0c49915cf6305ce6d2f1a1f4910066b79) *(lua)* Run cmd_util commands in build directory
- [`3c18dd00`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3c18dd005cf3d16be5b75a561bc16604a6cbc2a4) *(telemetry)* Add registry handle to events
- [`59b82ca7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/59b82ca7ccea30a96e698b19d53b1e66af63473c) *(pkg)* Implement transaction system for package operations
- [`01aa7db8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/01aa7db8a5825433736e821d253a6cdc8333be61) *(pkg)* Allow explicit version for package build and install
- [`7fb83022`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7fb83022d774534c902b44d2e94fb0815e9aafa9) *(uninstall)* Add scope options for uninstall command
- [`f2581b16`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f2581b16862d6710b8d2571c8c950099bccf323e) *(install)* Implement parallel package installation
- [`9dce2854`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9dce2854cbcc74fc5297125a43c7ee40cff32d2c) *(create)* Revamp app creation with package templates
- [`6a84edf9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6a84edf9f1d080107863b12bcdf89515630843c4) *(install)* Add multi-progress bars for parallel operations
- [`45a073d4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/45a073d48566b9c71a1475b7ac50d38c118c3d4b) *(cmd)* Improve package CLI commands and error handling
- [`3c3193dc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3c3193dcb251da15ac52d49bca133ecc1eb09089) *(cli)* Add CLI commands for package state and queries
- [`fdeb0ff2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fdeb0ff2ba3296618f5c07f9abdd7d4ff714b756) *(pkg)* Implement package rollback system
- [`e20d7d94`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e20d7d94407ee2cc1717a5948fa690af4479ae37) *(extension)* Introduce package extension management
- [`afaeee60`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/afaeee60657e47369646abdebbe2e50c676e4dee) *(pgp)* Integrate PGP for package verification
- [`febdbd33`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/febdbd33e6dc917d0e762dbc1aaa9e8ff9b83f6f) *(pkg)* Add package lifecycle management operations
- [`f4652533`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f4652533c4713652873e27bfea3efff5304ae5fb) Implement robust package installation and execution flow
- [`b39f3262`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b39f3262212aee1fd6a64d4717c0259e518f6c14) *(pkg)* Add package recording and robust error handling
- [`f8136770`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f81367707d3d503bd3194c4f836b46107213a611) *(install)* Add --save option for project packages
- [`03b76013`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/03b7601307cc5bf4447c33ce44a9ea85b06a9555) *(hooks)* Add package lifecycle hooks
- [`463dca87`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/463dca87f62d3a53427b6c063252673d0defa6cf) *(cli)* Add 'owner' and 'files' commands
- [`2606f316`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2606f3163ed2da6a4040b52988abdef73b852ece) *(pkg)* Implement global lock and atomic package installation
- [`9ec68d68`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9ec68d684fe38180ce0d7aacbed7eead4fecd46a) *(build)* Add PGP signing for packages
- [`3924ffbf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3924ffbf8d956789620731433661bfa2ae8b7a7b) *(install)* Add project scope and CLI flags
- [`80533e27`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/80533e27b6df23092a934ddf13e05455c8fe9306) *(config)* Implement layered configuration system
- [`8f1b8715`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8f1b8715557286bcbd2bb06eded6e43a5587dcba) *(ext)* Implement PGP key management to extensions
- [`a5a9a873`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a5a9a873a3d2dc90e10b840493f38d1841d62dbf) *(about)* Add packager information to about command
- [`676f8829`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/676f88291bd9ec91b2620d98f990eb59953decc0) *(lockfile)* Implement zoi.lock for package integrity
- [`b4d9b6e2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b4d9b6e21bc9dd265a38ffd5d1b6285405956558) *(pkg)* Introduce project-local package scope
- [`dd1136e4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dd1136e419c51086f9935106b369bc0a9cdd8de4) *(lua/utils)* Add find and enhance extract utilities
- [`ab97cc2c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ab97cc2cbf8dcaf975af62687ffa671113b96999) *(lua)* Add utility to extract various archive formats
- [`fc751a2c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fc751a2c6aaecaeec604d5e3db052206cdf2481a) *(security)* Add PGP signature verification and MD5 hashing to Lua
- [`107d67a9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/107d67a96f090b1978509e1dcca9ac38150c060d) *(pgp)* Add command to verify detached signatures
- [`5fa1c4d7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5fa1c4d7d7be2d6214692cf4590fcefcbc7d31b4) *(lua)* Add advanced Git API and file import to Lua
- [`c1ac66fe`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c1ac66fe8b5babcf97ab2d8d80d8843d59c820fb) *(lua)* Introduce Lua scripting utilities
- [`1104a127`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1104a1278b7a57b5f2c273ee851c18c654af6006) *(pkg-keys)* Enhance key management for signature verification
- [`1adf51ce`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1adf51cee4ff55b99415646677bed69a99c3214b) *(about)* Show PostHog and Registry configuration
- [`a351bb01`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a351bb014e6a65f9b3e066a66376002af7dc95e0) *(pgp)* Add command to show stored public key
- [`57e305af`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/57e305af82b714ebd621b09410d19caa8f07801c) *(upgrade)* Display changelog link after successful upgrade
- [`0cdde5d2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0cdde5d282f60a0ec5c5bf605c196da5a26b4afe) *(pkg)* Enhance repository filtering and display
- [`ab965d48`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ab965d48a740ab81e09fee38e793e979151a75ea) *(man)* Generate man pages for subcommands
- [`71dd9b5e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/71dd9b5edfe4c693918c177e9479f9330df9080c) *(pkg)* Refine build command mapping for OS platforms
- [`48ddbda7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/48ddbda769e75040967e9bff16c583b9feb70f72) *(meta)* Add meta command to generate resolved package JSON
- [`54868fb3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/54868fb33f8a3e28efc8edc678a3464429f85508) *(resolve)* Add support for direct git package sources
- [`8ba54fe2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8ba54fe2fd2642983cbe46d2bf091aac1fc5150e) *(pkg)* Enhance package resolution and initial config
- [`0f0f785c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0f0f785c069a5464e11e37b4c8d40f7f2b7854cd) *(registry)* Display descriptions and refine repo resolution
- [`debcee71`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/debcee71164faf6c814cbe64630b46c27f76195a) *(cli)* Add helper command
- [`b62f8e5b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b62f8e5b30626a8bbc4e9b6d7757b7984873036e) *(registry)* Implement support for multiple package registries
- [`05e4c769`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/05e4c769ed9e3a55364f4adf9fc25b1d14e1a778) *(pkg)* Enhance package installation with PGP verification
- [`7e632235`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7e6322355c275ecf6ff8117495f6f98cc9cb72d7) *(upgrade)* Warn when self-upgrading package manager installations
- [`913f490d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/913f490df3c2288d49c18ee1bdc98c5f1be9a3f2) *(install)* Implement installer package method and uninstall
- [`b72d42a4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b72d42a466c9166b2a4efae8944c68cbcde24120) *(install)* Prevent redundant manual installs after binary installation
- [`684fa7b4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/684fa7b4693def57c99d3f480fffa6bab4713a71) *(meta)* Add version argument for metadata generation
- [`dc712627`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dc7126278f8dbcc6e13e19ae79d4cf871e41960c) *(cli)* Add hidden command to print man page
- [`ca3cdceb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ca3cdceb5c249a97de64b38b43edfd1051165524) *(packaging)* Add man page generation to package builds
- [`a28e17ea`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a28e17ea671545484d3dd94b344ba3914b8713dd) *(lua)* Add fetch utility for making web requests
- [`299133e2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/299133e21c1492370f521c16dbc9298efc97fd19) *(pkg/package)* Expand platform resolution for architecture inference

### ➡️ Migrations

- [`baeaa064`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/baeaa0647940f29f288706c42989e33850ba76d2) *(lockfile)* Introduce custom package lockfile

### 🎯 UX

- [`1569c7ad`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1569c7ad24b58cb97e858c3509a467eb302f55f2) *(pgp)* Add 'rm' alias for remove command

### 🏗️ Structure

- [`3b8a36e5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3b8a36e5f45b73240e2c6a89bd3e7bd7c9f985d8) *(scripts)* Rename build directory to scripts

### 🔒 Security

- [`1d0278bf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1d0278bfa24d1f80351163eef607666aebe018e1) *(reporting)* Update vulnerability reporting guidelines

### 🔧 Configuration

- [`681fdfd9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/681fdfd9a85020ae74e2aefcacbb5e9c60afd3e8) *(registry)* Use build-time configurable default registry
- [`6c249336`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6c24933698201485f633cfd3f264b46dce60c361) *(Cargo)* Specify minimum Rust version

### 🛠️ Build

- [`bd4b233c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bd4b233cdaf6862fcb82c621bd9ba299fe292663) *(build)* Refactor environment variable loading
- [`c62da5d8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c62da5d8d4160319391379f5edd8e0a5f5af5e5f) Update zoi.yaml
- [`5d96b384`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5d96b384715b42c7aa6a9d83a305e9a07b68bb08) *(cargo)* Gate utility binaries behind 'tools' feature
- [`7f9d4c21`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7f9d4c213f300500f508ac9d58e753de6766e737) Update Cargo dependencies and minimum Rust version to 1.88.0
- [`04e4d472`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/04e4d472d8366a76f8c07c21dfee6516ceaf5d68) Add '--bin zoi' to build scripts
- [`eccc1fb4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eccc1fb4afcfba257cc374e706ecc57592798ed9) *(tools)* Add CLI completion and man page generation
- [`a5f3349d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a5f3349d2035dae150b3527a4ac3fb2d0f5c2fd8) Add 'build' make command
- [`4d47e920`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4d47e92004b8b82d317fd881084d21c4295b1307) Add 'help' make command
- [`efe7eadf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/efe7eadf8995d71a4692fb88a3f2f9dec476e17a) *(setup)* Consolidate shell configuration
- [`4fb8264b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4fb8264bed24b1d09c035315cdc5c401c1de6e9b) Remove FreeBSD/OpenBSD support
- [`1ac145c6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1ac145c6ff44c680278a3e3463c891afde6e1c9d) Update build scripts

### 🛡️ Dependencies

- [`1b1b6330`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1b1b63306005a11e636420cf5b460d14f122f424) Update Cargo dependencies
- [`ed8e0fef`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ed8e0fefbafd15f52774beca2b015b4cc6409ec5) Add rayon parallel iteration library
- [`4ae18d43`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4ae18d43da3e4036097054e7c0fb45d8f043fb57) *(cargo)* Remove unused cyclonedx-bom and purl crates

### 🩹 Bug Fixes

- [`29af2162`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/29af21628ce8672a6314284fdf271a67080c6c21) *(sync)* Use compiled-in default registry when unset
- [`0d48ba37`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d48ba37fd0bfac80bdb98e813542654156982a2) Remove installed_at for zoi.lock
- [`0c6c33d4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0c6c33d4c842c7ae5df2564d86896553316be4cb) *(pkg)* Improve uninstall error handling and messages
- [`fe2203ce`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fe2203ce5d53e9905fa84b5bc4378441951f1bdb) *(pkg)* Remove symlinks before package directory during uninstall
- [`0a55255f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0a55255fe3c6260dae41a2a76ffc308b4aa4f97a) *(install)* Prevent duplicate package installations
- [`613d1fef`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/613d1fef70201c9753fd63ec40d651cd72fe2883) Tests in lib.rs
- [`0277450f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0277450f159b9990c960d8e9c5d766293e083b05) *(pkg)* Ensure symlinks are removed on uninstall
- [`4b80db7b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4b80db7bb7b7ac4600515e48a163772a98a49f1c) *(packaging)* Use GitLab project ID for release fetching
- [`69f57ae4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/69f57ae4399d28ccb7f01b6f17e45ede2862f775) *(update)* Correct package resolution for update command
- [`05f83753`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/05f83753b33560ef539a2b53952d3ac65f3dfea6) *(path)* Correct PATH verification for custom definitions [#24](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/24)
- [`b707a1e2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b707a1e211f5f91284e6e5b183ede7c57fdde256) *(pkg)* Prevent resolution of nested packages

## [Prod. Beta 5.0.5](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-5.0.5) - 2025-09-09

### ➡️ Migrations

- [`04ef5ff9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/04ef5ff9062878a6b90afce7626eb0d0452f78d2) *(pkg)* Use Lua for package definitions

## [Prod. Beta 5.0.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-5.0.4) - 2025-09-09

### ✨ Features

- [`6b6da5f8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6b6da5f8e3ebe65d3156e52b15f84f46de120a78) *(package)* Add custom file staging and installation

## [Prod. Beta 5.0.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-5.0.3) - 2025-09-09

### ✨ Features

- [`097ba5b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/097ba5b7b815d2dddf9ecc5d8c312d2b27b52526) *(package)* Add Docker build support for source packages

## [Prod. Beta 5.0.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-5.0.0) - 2025-09-09

### ♻️ Refactor

- [`801f012e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/801f012e85b8b0686ce55354ac6b76fa16b8ce08) *(pkg)* Simplify archive filename and URL template
- [`1b73e15e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1b73e15e40ca12cb66ddba75508f3aa754ea6e03) *(cmd)* Adapt modules to new package resolution signature
- [`37627a47`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/37627a479dfd3c8405393e9efe97e3ae9e52202a) *(pkg)* Remove dynamic variable replacements
- [`111be67b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/111be67b7a7e734b9d26e6cfbca6c7d4367ac8ff) *(cli)* Restructure update command arguments and improve help output

### ✨ Features

- [`eeb9ba59`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/eeb9ba59a9e45596de10eb43d03d2c44adf8ed99) *(meta)* Allow specifying installation type for meta generation
- [`7050c0f2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7050c0f238e0b0cd34a7854a3e5c60ee22bb49b4) *(api)* Expose core functionality as public library API
- [`4a296a88`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4a296a88c65daa5022762518aaddd66c045b2dd7) *(package)* Add source installation support
- [`3d06c4fe`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3d06c4fe67b8b00659593d038883262a8841bd0e) *(pgp)* Add command to search PGP keys
- [`327c8a58`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/327c8a5844c4615c45caadda564114fc99673615) *(package)* Add multi-platform build capability
- [`b66e4c28`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b66e4c28472c1e356ccc9d0429e2a1ac84c29729) *(pkg)* Support direct package names in repo installs
- [`5d87b9fc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5d87b9fcc0d9fb86a74a5753f228b8d316777a0c) *(install)* Add support for installing from git repositories
- [`f4076bb4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f4076bb4f5fd3ba14fcf9108cbde24af0baa4db4) *(pkg)* Add package installation scope
- [`0e8fb6b5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0e8fb6b585ce96a70e8e1f95e12623f2e185cfc8) *(pkg)* Implement meta-build-install and update package resolution
- [`010abef9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/010abef9c7ff7cf9e7de8a98a455f942802d023e) *(pkg)* Implement pre-built package installation from repos
- [`bc5716e8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bc5716e8bd32ba621e0a596151bdd1f4de0684c9) *(pgp)* Implement PGP key import from URL and list command
- [`1e0b0f5e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1e0b0f5e0e889b5e97bdca174f0ca4af1e416bc5) *(pgp)* Add PGP key management
- [`196f8491`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/196f849181aa8357dc47d394db32ce9d0b59bb32) *(package)* Add package install command
- [`0ded3387`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0ded33870ce00a893cb00f2f02d7dc94500d6c4f) *(package)* Add CLI commands for package creation
- [`cd787258`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cd787258a7beac90fdbda33ba7b74115a55a665c) *(pkg)* Support structured package database
- [`034a59bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/034a59bbb8a7aa55f48b8291a67bde2dd1c70fbe) *(extension)* Allow extensions to manage project configuration file
- [`da25b120`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/da25b12029e2b369aa7c5c560b5d2332d5ba5adc) *(script-handler)* Implement script package uninstallation
- [`87aa8f1a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/87aa8f1a16f8b33cab881eb645f9f8305254189f) *(man)* Enhance man command with local caching and raw display
- [`0635e245`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0635e2458f578ee5c063b278c99d840b674bf4dc) *(dev-setup)* Implement comprehensive testing and formatting
- [`6f92aa09`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6f92aa09fa439f3136efa847333e6ea8f4af029d) *(cli)* Add new 'man' command for package manuals
- [`ab1c74ad`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ab1c74ad13ecdec1e29f5b7668b5f97e3ff5d149) *(script)* Add support for script package type
- [`1cb7807f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1cb7807fb7932b10b9b8b55cbdf7032b393da1e1) *(show)* Display package installation status
- [`7e830725`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7e8307258e7e18f0f4cc3605825ed6410dd6e153) *(pkg)* Implement interactive package selection
- [`dd97d915`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dd97d915dba6444f77f89dcb2c5f664967be0edb) *(install)* Add --all-optional flag to install command
- [`dd8d0769`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dd8d0769697380fa8eb00091061f3ac5b6edef9a) *(show)* Add license verification
- [`9150ca86`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9150ca86a17cca0785bc5be65a4c84633dc32d93) *(cli)* Enhance package completions and auto-setup
- [`2f068377`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2f068377f450075150b0dc47af708df3fe7b38b1) *(config)* Allow platform-specific commands and environment variables
- [`fcd1c770`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fcd1c77012f2bbe8e985c80717c6e5d75f7d0b97) *(sync)* Add --no-pm flag to skip package manager checks
- [`6afa42d9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6afa42d96ac9986d0e33c01c7aa7e93259d01854) *(sync)* Add fallback mirrors for package database
- [`1ec76c7c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1ec76c7cce917529bce611eb99a3278ebf373a3f) *(gemini)* Add AI flow for GitLab operations

### ➡️ Migrations

- [`d91a2c1d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d91a2c1d42d5d20239d3444b7a68417d8bde0882) *(pkg-format)* Switch to Lua for package definitions
- [`b41dee2f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b41dee2fed84c12a022affd0e496174751919cce) *(parser)* Transition to Lua package definitions
- [`86ec8059`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/86ec80590a6cf0209608c5b0e6c28667f543af6d) *(scripts)* Migrate install scripts to zillowe.pages.dev

### 🎯 UX

- [`8c710a28`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8c710a2862cec385ed593a9066bd1bcd4d6eb8ba) *(cmd)* Condense repository names in list and search output
- [`dfb20d07`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dfb20d073a3d701ea674d672f09ee28577f41c9d) *(cli)* Add package name suggestions to CLI arguments

### 🔒 Security

- [`51a6afce`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/51a6afce1372170f6d3d942d71bd4884ab0a115b) *(package)* Implement PGP signature verification
- [`d82c9288`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d82c928846d88e86a5fdf8efcfd7771edd4cea76) *(install)* Implement GPG signature verification

### 🔧 Configuration

- [`1201c6c6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1201c6c627d20e14914243f098e9dd96efe686c7) *(about)* Add contact email to about command
- [`ac17064d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ac17064dd3ed4e19b2f145f4c598baeebdf8eaa5) *(gemini)* Set up client credentials

### 🛠️ Build

- [`125217f1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/125217f19ac130cbc4953c329af70827f400994f) *(sync)* Load sync fallbacks from repo.yaml
- [`c4111789`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c4111789c0257d0b2c679f7f3e38b1f84bb5c609) *(docker)* Add Docker build configuration

### 🛡️ Dependencies

- [`8574774a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8574774a8f3e081034a38511c3dcb384feb46aa2) *(cargo)* Add mlua crate

### 🧹 Cleanup

- [`6711b6c1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6711b6c1e7b7fa0aff55ace362ca78f783197cd4) *(cli)* Remove interactive package creation command

### 🩹 Bug Fixes

- [`0cd31458`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0cd31458375cb3646cf577899b18dc0d5ecb681d) *(build)* Correct checksum mismatch error message formatting
- [`fdac7ea7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fdac7ea7d9985a3c889dc9b48a60b9899771b7cf) *(windows)* Initialize colored crate output

## [Prod. Beta 4.3.7](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.7) - 2025-08-20

### ♻️ Refactor

- [`6d1bdb13`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6d1bdb13fad8449e7caec360d8eb7ca384e13aff) *(dependencies)* Remove pre-installation conflict checks
- [`1320ddaf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1320ddafae636af04622d09f889fea780f8c48bb) Enhance package resolution and CLI output

### ✨ Features

- [`a7c6b123`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a7c6b1237edd8326b754f70cdad993961d94366e) *(pkg)* Add package update command
- [`6333d541`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6333d5415ecd0e9370b5e60be3358094789cbad8) *(exec)* Execute commands via shell

### 🧹 Cleanup

- [`4ffbdc73`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4ffbdc733a46085102ba864d01fdddfb3889bb06) *(pkg)* Remove external command conflict check

## [Prod. Beta 4.3.6](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.6) - 2025-08-19

### ♻️ Refactor

- [`2e807772`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2e807772f5fa32454a6d95b6a119dd1917a49873) *(pkg-resolve)* Remove alt source caching and improve download reliability
- [`b4b75eb4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b4b75eb473f4736e5ba3a9266da2cff2aac5b431) *(path)* Refine PATH check output logic

### ✨ Features

- [`4288c783`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4288c783423dc3d906435cd328ef674326c06dcc) *(install)* Add license validation to packages

### ➡️ Migrations

- [`d2f82770`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d2f827708397a55c5a9da0207fd34b02d12da823) *(sbom)* Migrate package recording to CycloneDX SBOM

## [Prod. Beta 4.3.5](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.5) - 2025-08-18

### ✨ Features

- [`b0349dbb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b0349dbbd782df4010edfaa0726f88e29190fcbc) *(shell)* Add Elvish shell path setup
- [`77a03dd6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/77a03dd68120ec8f95d8e2297cebada215668b36) *(shell)* Add setup command to configure shell PATH

### 🎯 UX

- [`4e0f797a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4e0f797a228b3e0001fdacc04c2926f2f5ea9525) *(path)* Enhance PATH warning for better user guidance

## [Prod. Beta 4.3.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.4) - 2025-08-18

### ✨ Features

- [`87421dc9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/87421dc965985ae0370a9983fa8ea80686acdc02) *(install)* Add package recording and lockfile installation

## [Prod. Beta 4.3.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.3) - 2025-08-17

### ✨ Features

- [`cf91a8c7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cf91a8c758b6014b91350dfcbffc53d3be0d39bc) *(pkg)* Add sharable install manifests

## [Prod. Beta 4.3.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.2) - 2025-08-17

### ♻️ Refactor

- [`6d8a80f1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6d8a80f1bf1f6f0a6ad0c4d461c1d94e64b502f8) *(deps)* Specify optional dependency type in installation output
- [`160fedb7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/160fedb7a74b74188419d89205e1c1c3babad6dd) *(upgrade)* Streamline patch upgrade by using current executable

### ✨ Features

- [`615379e0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/615379e09a2b36a29619ca967cea2ed4d759ca42) *(service)* Add Docker Compose support
- [`e7f5ffd1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e7f5ffd16a8f79eac891ce1c6ac69fb037122b0a) *(about)* Include documentation URL in output

## [Prod. Beta 4.3.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.1) - 2025-08-16

### ♻️ Refactor

- [`a13e59db`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a13e59dba75349eacbc9e58e6f22160eb9ab6bf5) Address Clippy warnings across codebase

### ✨ Features

- [`d54cea42`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d54cea42b30eb7377d545b9026b685df7684b0e7) *(pkg)* Prompt user with important package updates
- [`82829a58`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/82829a584cddd279b574274f1fce52b0a2bb3085) *(pkg)* Add library package type and pkg-config command
- [`50711805`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/507118050cb5246996650574686e8df1134b2755) *(pkg)* Add rollback command and functionality
- [`167b83da`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/167b83da9681261cd1829bc70aa758a01f2a78f3) *(extension)* Add extension management commands
- [`9f07d860`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9f07d8605294e0f32451abaf72b98ea4cb95dec1) *(config)* Manage external git repositories

### 🛠️ Build

- [`e1386a0e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e1386a0e611efdc0a37cf31c7ea91c8ebb88eb55) Add dedicated lint command

## [Prod. Beta 4.3.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.3.0) - 2025-08-15

### ♻️ Refactor

- [`6250a894`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6250a894c45ee2c1556d3193a000997d51910057) *(pkg)* Improve source install binary linking

### ✨ Features

- [`5bdd7299`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5bdd7299889ba1788f7e1a3255c54f0ec62fb8ca) *(search)* Paginate search command output
- [`bff37e81`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bff37e8197fc4c8900ff9a09a564df632e038c77) *(git)* Add Codeberg support for latest tag resolution
- [`418b66b1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/418b66b14698c342cad495c9f75fc9b985c6c9df) *(pkg)* Add {git} placeholder to package install URLs
- [`44f2e83f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/44f2e83f83b7296e29f6a0b46b62182538f32d61) *(show)* Add specific binary types to package info
- [`29daac2d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/29daac2d727d01676a5b160fb0dca03263be698d) *(pkg)* Allow {git} placeholder in install URLs
- [`96392f27`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/96392f2749d9a1f2e350c3908eeb242fdbf74951) *(install)* Implement binary package installation
- [`6bb434cd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6bb434cdeb9657f2dde9e30fcdc3f42cb5574ea0) *(upgrade)* Allow specifying tag or branch for upgrade
- [`c70a2434`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c70a2434b6d10bbd9d70a0b05cf986814ca938ac) *(shell)* Add shell command for completion management

### 🛠️ Build

- [`fc55c7b2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fc55c7b23029973c517736ef9bf8d602e4002311) *(release)* Add notes script to CI artifacts

### 🩹 Bug Fixes

- [`e30508bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e30508bb0d3e8c03231c3f6724b6617b1de64761) *(ci)* Fixing CI add bash
- [`f89200dd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f89200dd7416982604c0a358f2cbb08091467360) *(pkg)* Conditionally compile symlink calls for Unix

## [Prod. Beta 4.2.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.2.3) - 2025-08-13

### ✨ Features

- [`844fe05b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/844fe05bbb29a993113afecdc42c359fe9f089c9) *(pkg)* Resolve package versions from Git release tags

## [Prod. Beta 4.2.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.2.2) - 2025-08-13

### ✨ Features

- [`6bd31f34`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6bd31f34394e648df508c4380ccd60ea2fddc801) *(upgrade)* Add full and force options

## [Prod. Beta 4.2.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-4.2.1) - 2025-08-13

### 🎯 UX

- [`78394709`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/78394709fe3a0519dbf13cf2b7de8da87c730cd0) *(cli)* Improve auto-completion for source arguments

### 🩹 Bug Fixes

- [`2ee338d8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2ee338d8694bcebe288b2fce51fc4ac76eed5e7f) *(dependencies)* Fix parsing for package names starting with '@'

## [Prod. Beta 4.2.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.2.0) - 2025-08-12

### ♻️ Refactor

- [`aa105aba`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/aa105aba688e0cb6e7d040621bf7bb1b2f421462) Update Config.toml

### ✨ Features

- [`0f1afd74`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0f1afd7435e2ce2af26b0ac8233770d64ffcbb64) *(sync)* Add registry management for package database
- [`0d03f3e4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0d03f3e487acc7087b5e2bde9b38438a51a3119f) *(pkg)* Allow nested paths for git package sources
- [`98ad7894`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/98ad789436bd512052de20332b23f0aa11106ccb) *(pkg)* Improve conflict detection

### 🏗️ Structure

- [`726f9739`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/726f973902a5f62a9f4087bb858ec6fb4ec53f8c) *(core)* Rename package and restructure as library

## [Prod. Beta 4.1.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.1.3) - 2025-08-12

### 🛠️ Build

- [`820de5cc`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/820de5cc9719372e6eb3d5d90b79fd373df5d760) *(pkg)* Enhance dependency resolution robustness

## [Prod. Beta 4.1.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.1.2) - 2025-08-11

### ✨ Features

- [`e73211e1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e73211e1fc8c2c6c962c3440bfa19233640200ca) *(cmd)* Pass arguments to custom commands
- [`d802d499`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d802d4996d93ee9c6193fb29ff477ecf05b06af6) *(cmd)* Add interactive package file creation command
- [`4b896345`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4b896345e9bbf8d06afe8a37f45f170e6cbf7a53) *(schema)* Add JSON schema for pkg.yaml validation

### 🔧 Configuration

- [`a8dc9098`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a8dc9098741343721659a018aa9f2c38c79eafcc) *(pkg-config)* Define Zoi package configuration schema

## [Prod. Beta 4.1.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.1.1) - 2025-08-11

### ✨ Features

- [`4c6aed5e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4c6aed5e8fef6b1bae4ba28614ba84175fb57868) *(create)* Add pre-creation check for existing app directory
- [`6980e114`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6980e114a69cbc09f3cc0604642f53a07f4f3093) *(cmd)* Add 'create' command for application packages

## [Prod. Beta 4.1.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.1.0) - 2025-08-11

### ✨ Features

- [`68d78dac`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/68d78dac619644af7a5bec263a1e49d1aa038ca0) *(pkg)* Add conflict detection for Zoi packages

### 🛡️ Dependencies

- [`e36051d6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e36051d6d64c12400c9933fb3567d5f1471f00bc) Update

## [Prod. Beta 4.0.4](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.0.4) - 2025-08-09

### ✨ Features

- [`a551b128`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a551b12852025a4bd4cd764db0fd73ed1f657c8a) *(pkg)* Add script and Volta package manager support
- [`e55478a2`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e55478a262943d534238feda82e24cd5623c34e2) *(deps)* Add support for dependency versioning

## [Prod. Beta 4.0.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-4.0.3) - 2025-08-09

### ♻️ Refactor

- [`5241953e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5241953efd4a3cda368ccb1404566e4297e45939) *(cli)* Enhance input parsing and error handling

## [Prod. Beta 4.0.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.0.2) - 2025-08-09

### ✨ Features

- [`6e4aaa74`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6e4aaa747cd1698e420bea562c14c7a8408d7da4) *(pkg)* Add readme field to package type
- [`a7183c71`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a7183c71ca254eb6fa2ca5b34585d02647cc5791) *(telemetry)* Include package version

## [Prod. Beta 4.0.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-4.0.1) - 2025-08-09

### 🛠️ Build

- [`2121be1f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2121be1f21a82e09a7aaaed0ebf68056ba7fd18f) *(build)* Use dotenvy for environment variable loading

## [Prod. Beta 4.0.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-4.0.0) - 2025-08-09

### ✨ Features

- [`24d981ee`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/24d981eec12f73ae40d2559e6d98946f93d294d0) *(telemetry)* Add opt-in usage analytics
- [`6158f050`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6158f0504e9ce88ac97501990f37be4b1bb00583) *(install)* Add tag and branch options for source installs
- [`b9c0673c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b9c0673c438c2222458cbe50097797d7f111c3a5) Introduce package tags and improve network resilience

### 📈 Tracking

- [`66627608`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/666276087fc6e3ff9e95145767a1a860a588a9db) *(telemetry)* Track clone, exec, and uninstall commands

### 🔒 Security

- [`8b6b9a20`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8b6b9a2025f8250b90c41b17b3d6145ba09b5434) *(pkg)* Warn on insecure HTTP downloads

### 🛡️ Dependencies

- [`ef787b10`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ef787b101e68b981ebc976d9fb5f7137f1a881d7) *(cargo)* Update and clean up dependencies

## [Prod. Beta 3.8.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.8.2) - 2025-08-08

### ✨ Features

- [`e288a0f9`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e288a0f9451cdcf952be0af13298060aa3b897ce) Add support for windows-arm64 binaries

## [Prod. Beta 3.8.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.8.0) - 2025-08-08

### ♻️ Refactor

- [`256c59d3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/256c59d3ddde30b062337b6c40b667c23617295b) *(build)* Improve binary patch generation and application

### ✨ Features

- [`8329d885`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8329d8851f43799439cf7495ef91913367bf659b) *(deps)* Expand supported package managers and document dependencies
- [`18ec0c0e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/18ec0c0e11ba2950d841cd1d6781074ae087d44d) *(repo)* Add git subcommands and command aliases
- [`9850b598`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9850b59875ac66e27cbebddc7a8c3fe6853b7db7) *(deps)* Enhance dependency schema with selectable options

### 🎯 UX

- [`7dcb6198`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7dcb619882e3eb7392743c627a994b2127629309) *(dependencies)* Enhance dependency output format

## [Prod. Beta 3.7.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.7.2) - 2025-08-07

### 🛠️ Build

- [`6c30ae72`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6c30ae72f142793bc6192b5b4e76e5a941f4b872) *(upgrade)* Adjust patch upgrade strategy for archives

## [Prod. Beta 3.6.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.6.0) - 2025-08-07

### ♻️ Refactor

- [`f6d350fa`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f6d350faef608d4469ced260c694e74e4da80b0e) *(pkg)* Migrate GPG signature verification

### ✨ Features

- [`d878267e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/d878267e1e85e88842958443e6c0981ca00898ac) *(security)* Add GPG key fingerprint support

## [Prod. Beta 3.5.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.5.0) - 2025-08-06

### ♻️ Refactor

- [`6896d228`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6896d2282cf6aeab7ffff874fcd8d46da00c3d29) Move from 'sh' and 'cmd' to 'bash' and 'pwsh'

### 🔒 Security

- [`afbe43cd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/afbe43cdd5555ff23522261d0e0b172c28c92374) *(pkg)* Implement GPG signature verification for package artifacts

## [Prod. Beta 3.4.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.4.2) - 2025-08-06

### ✨ Features

- [`51f9bf9c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/51f9bf9c7c13e46513a59dbce028b16c072c213f) *(pkg)* Add pre-installation conflict detection
- [`7b88c07d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7b88c07d48a81c154595b28b340149fd2a0d9f55) *(pkg)* Improve dependency handling and uninstallation

## [Prod. Beta 3.4.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.4.1) - 2025-08-05

### 🩹 Bug Fixes

- [`7e5607e7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7e5607e775657887f16bfb3f1e369db63ca07a03) *(upgrade)* Standardize version parsing for releases

## [Prod. Beta 3.4.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.4.0) - 2025-08-05

### ✨ Features

- [`779c0960`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/779c0960c7d25ee44ad1e7b06bb0320431d83762) Enhance package management and CLI command capabilities
- [`f42f5ed0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f42f5ed0456b69be1c178f412e3c5b13d07d5b3e) *(install)* Enable multi-package installation
- [`5c71aada`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/5c71aadaf76c6840274b1d7a13229dbafa9735f2) *(sync)* Add external Git repository synchronization

## [Prod. Beta 3.3.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.3.2) - 2025-08-04

### 🩹 Bug Fixes

- [`29d377a1`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/29d377a1d56c84d547b47b5285661be5232afa7c) *(patch)* Refine binary patch handling

## [Prod. Beta 3.3.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.3.1) - 2025-08-03

### ✨ Features

- [`04041b2c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/04041b2c06551de44b5a286da0306c53b2eab54d) *(pkg)* Enhance package installation and resolution

## [Prod. Beta 3.3.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.3.0) - 2025-08-03

### ✨ Features

- [`22b53bc8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/22b53bc89f48ca27032d9942e698c76939c08235) *(repo)* Allow adding git repos as package sources
- [`813eab27`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/813eab27f00f41d0cacd0fb8bd5f1fe6a6b44f16) Add optional dependency resolution and CLI aliases

## [Prod. Beta 3.2.7](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.2.7) - 2025-08-02

### ✨ Features

- [`e6534b44`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/e6534b44c6c253863ddd8d354cfeba1f51a70f44) *(pkg)* Add MacPorts and Conda package manager support

## [Prod. Beta 3.2.5](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.2.5) - 2025-07-31

### ♻️ Refactor

- [`884bd7b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/884bd7b763ab5a1ff86a34b6b5c545f0f78dec70) *(upgrade)* Use 'no_' methods for HTTP compression

## [Prod. Beta 3.2.3](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.2.3) - 2025-07-31

### ✨ Features

- [`947df91d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/947df91d293854d39ad1f2c3607657698aad9db9) *(upgrade)* Display download progress for patches

## [Prod. Beta 3.2.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-3.2.2) - 2025-07-31

### ✨ Features

- [`2a78ba09`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/2a78ba094da4b428a8e1bc2ec674189909846c21) *(pkg)* Add support for more dependency managers

## [Prod. Beta 3.2.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.2.0) - 2025-07-30

### ✨ Features

- [`b33bc9ce`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b33bc9ce310d1d497ff4d227f4749019037310c6) Introduce service and config package types

## [Prod. Beta 3.1.9](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.1.9) - 2025-07-30

### ♻️ Refactor

- [`385f9fe5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/385f9fe597ce55d97ff26fd521a51318d40d956b) *(pkg)* Update remote version resolution

## [Prod. Beta 3.0.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-3.0.0) - 2025-07-29

### ♻️ Refactor

- [`c25d11d7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c25d11d7397756e23c9f44fc90735f77ae798f8d) *(cmd)* Upgrade command
- [`1feb4535`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1feb4535af5cc74f0f0309b0037c3812ac77b946) *(upgrade)* Enhance version comparison for self-update

### ✨ Features

- [`60d7270b`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/60d7270bda32bf9cf4b4b214aed942afaa16f8d4) *(upgrade)* Implement patch-based self-update [#13](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/13)
- [`f41df585`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f41df5855286206637786b649bcbc1fc976e2dfc) *(pkg, cmd)* Implement flexible versioning and installation scopes
- [`fe2668bd`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/fe2668bd45be0134ea0fc48116e5728717c63c9b) *(pkg)* Add package collections and alt source resolution
- [`dbff8ee6`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/dbff8ee65e08987eea77f1f46e06a19805858c23) Enhance output and add repository warnings
- [`1061627e`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1061627e41b860f6a746c06cee98eed38e64ad40) *(platform)* Add FreeBSD and OpenBSD support [#17](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/17)

### 🩹 Bug Fixes

- [`1ef755bb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1ef755bb9154574e22c934dd816e5c0ae118700f) Robustify environment PATH variable detection

## [Prod. Beta 2.5.6](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-2.5.6) - 2025-07-26

### ♻️ Refactor

- [`485d9842`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/485d9842e685e0ab21f737abea50f91df56f70ae) *(install)* Use 'macos' for Darwin OS

### ✨ Features

- [`c7e564ef`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c7e564efd7c6d6402b49e037f3929c97c7cd1d8a) *(env)* Automate PATH setup and verification
- [`8b1f8097`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8b1f8097592f86e4edafd8def9c8a3efde01bdf1) *(installer)* Add shell completions to install scripts

## [Prod. Beta 2.5.2](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-2.5.2) - 2025-07-25

### ✨ Features

- [`903b27bf`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/903b27bfd100049436cfd85356225a47eed5cfe8) *(cli)* Implement global non-interactive mode
- [`957f85a7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/957f85a77e941f1624260b0c3812cd222166edba) *(sync)* Improve package database sync

## [Prod. Beta 2.5.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-2.5.1) - 2025-07-24

### ✨ Features

- [`f6b4943d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f6b4943d67535b1ff407c053aadab94d07230c53) Allow repository filtering for list and search commands
- [`4c4911e0`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/4c4911e0af559da85b5fe654b496ebc207d2aae4) *(distribution)* Add Scoop package manager support

### 🩹 Bug Fixes

- [`b2448f37`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b2448f370a3d69b35ca558ddec1cff4c4bd68057) Version.json

## [Prod. Beta 2.5.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-2.5.0) - 2025-07-23

### ✨ Features

- [`8c531a16`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/8c531a16ee96b8765dfd49b2c9e7343fa1829cd5) *(pkg)* Add interactive install and compressed binary method
- [`7b9082b7`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7b9082b7add9e889a1aea61f1da70bd683d95dde) *(packaging)* Add AUR and Homebrew support

## [Prod. Beta 2.4.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Prod-Beta-2.4.0) - 2025-07-22

### ♻️ Refactor

- [`73baf123`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/73baf123bbefb2e0442f44db0cf7dba3e78920fd) *(repo)* Extract repository listing into helper

## [Prod. Beta 2.3.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-2.3.0) - 2025-07-21

### ✨ Features

- [`6a55c856`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6a55c856e152653507cf609d65bffc1de5407d8d) *(repo)* Add repository management commands
- [`17aa1483`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/17aa1483ba7c833e47811cb5a3e4c4183381f780) *(pkg)* Implement new package management commands
- [`ec8ed0cb`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ec8ed0cb75abf004d88fbf9925be271a59f3105d) *(version)* Add version management script

### 💼 Other

- [`1a4fd60c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/1a4fd60c66a019f7acfca32e5ca7a34c25db1afb) Automated CI fixes for 'main'

## [Prod. Beta 2.1.1](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-2.1.1) - 2025-07-18

### ✨ Features

- [`6dc009ff`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6dc009ff93c15381eb4365ec389c15703d9ec8b2) Implement Zoi self-upgrade command

## [Prod. Beta 2.0.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/tags/Prod-Beta-2.0.0) - 2025-07-16

### ♻️ Refactor

- [`83d08053`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/83d08053add1a36c677faa765d84b7e86160729e) Rust rewrite [#6](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/6) [#10](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/10)
- [`ce57e5c8`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/ce57e5c85738e73aee46a843c06a4c26aa75d559) Change GitLab repo namespace

### ✨ Features

- [`3c261462`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/3c2614626cc5724061991c906a275bc8cacd6b7c) *(pkg)* Add signing
- [`f74dfc0d`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f74dfc0d33f1e88a15774fb5aab3d2eb8b8383a0) *(pkg)* Add 'pkg doctor' command
- [`bcacf88f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bcacf88fb71fc49aa123df1f273b39744233c969) *(pkg)* Add 'pkg update' command
- [`0b412809`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/0b4128097dbf6f3250b70f5d46e0d3f9f3d9d163) *(pkg)* Add install dependencies logic
- [`c6e6aeef`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/c6e6aeef8f03e606f14356185bfa7e388ceb7002) New package 'search' and 'list' commands

### 🧪 Testing

- [`9b0e49e3`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/9b0e49e39b1e26cef348cc18a9d526c06d1b22f4) Testing Codeberg's CI/CD

## [Dev. Pre-Alpha 2.4.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Dev-Pre-Alpha-2.4.0) - 2025-04-27

## [Dev. Beta 1.2.1]

### ♻️ Refactor

- [`f1badc5a`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/f1badc5a2fa3bddf18e57fb052e90c1b9bec49c8) *info* Source system details from configuration.

### 🩹 Bug Fixes

- [`b8b0961c`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/b8b0961c9b00b3038c2a9aaa1bf4e4b6fb94c6b6) *cmd* Removed redundant error print and unused import.

## [Dev. Beta 1.2.0]

### ✨ Features

- [`11d0f583`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/11d0f583c6ee100d16c637f1c26bcd71db700922) *env* Made command interactive.
- [`bb9f64ff`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/bb9f64ffc6aa5e2b4b9de240c9ff5051c0aaf198) *env* Implemented Go version manager.

## [Dev. Beta 1.1.0]

### ✨ Features

- [`151f2f45`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/151f2f4588e1a1a956202b69e449b7344a8fde14) *update* Added --force flag for reinstallation.
- [`cee2da83`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/cee2da8374f56648b6017cd1d4a5f7a05a366022) *set* Added interactive mode for config values.
- [`6fc339b4`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/6fc339b408a18b11c66352d5ed587b28376ccc78) *run* Allowed interactive command selection.

## [Dev. Beta 1.0.0]

### ♻️ Refactor

- [`a2b4f4a5`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/a2b4f4a5cc65802f0d54e1bca24bca1b21f84619) Moved to Cobra for command-line tool and Viper for config.

## [Dev. Alpha 3.2.0]

### ✨ Features

- [`7c35bd9f`](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/commit/7c35bd9fcbaf8d772ea9fdc9641a507f3d45893b) Added update packages before installing.

## [Dev. Alpha 3.1.0]

### ✨ Features

- Added a bunch of features.

## [Dev. Alpha 3.0.0]

### ✨ Features

- Added `uninstall` subcommand to `zoi vm`.
- Allows users to remove specific installed language versions (e.g. `zoi vm uninstall go@1.20.0`).

### ♻️ Refactor

- Improved main `zoi` help message clarity.
- Refined command descriptions in the global `zoi help` output for better readability and understanding.

## [Dev. Alpha 2.0.0]

### ✨ Features

- Added version managing command.
- Added Go and Python version managing.

## [Dev. Alpha 1.0.0]

### ♻️ Refactor

- Major code rewrite and reformat.
- Moved the commands to a `commands` folder.
- Better code structure and better code overall.

## [Dev. Pre-Alpha 2.4.0](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/Dev-Pre-Alpha-2.4.0) - 2025-04-27

### 🛠️ Build

- Added update command that update Zoi.
- Added build all script that build arm64/amd64 versions of linux/macos/windows.

## [Dev. Pre-Alpha 2.3.0]

### ✨ Features

- Added install command that install system packages.

## [Dev. Pre-Alpha 2.2.0]

### ✨ Features

- Added set command that set the apps url in a config file.

## [Dev. Pre-Alpha 2.1.0]

### ✨ Features

- Added check command that checks network and golang + git versions.

## [Dev. Pre-Alpha 2.0.0]

### 🛠️ Build

- Added build scripts for Linux/MacOS and Windows.
- Moved from NodeJS to Golang.

### ➡️ Migrations

- Command usage for make changed from json file to yaml.

## [Dev. Pre-Alpha 1.4.0]

- Making the structure better.

## [Dev. Pre-Alpha 1.3.0]

- Adding the ability to create apps from a local json file.

## [Dev. Pre-Alpha 1.2.0]

- Making the app fetch the frameworks and apps from the website.

## [Dev. Pre-Alpha 1.1.0]

- Another rewriting some of the files.
- Rewriting some of the files.

## [Dev. Pre-Alpha 1.0.0]

- Adding the ability to create new apps and frameworks, adding Ruby on Rails support.
- The main foundation of the project.
- Init.
